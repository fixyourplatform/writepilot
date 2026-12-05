//! An acknowledgement belongs to one presentation, never to the shared frame counter.
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU8, AtomicU64, Ordering},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentationKind {
    Hint,
    Fix,
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PresentationStatus {
    Pending,
    Visible,
    Failed,
    Revoked,
}

/// Actual pixels committed by a tracked hint, independent of acknowledgement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HintPaint {
    #[default]
    None,
    /// Pixels typed text cannot be under: the line, or a panel clear of the field.
    Inline,
    Unsafe,
}

/// Status and ordinary revocation are nonblocking. Explicit input retirement
/// serializes with physical paint. Revocation remains terminal.
///
/// A frame that only lengthens the text of the frame before it, at the same place, continues that frame's lineage.
/// The lineage is one atomic word shared by its frames: the byte length of text a frame of it has physically shown
/// and acknowledged, and a broken mark. Any revocation, failure or vanishing of the pixels breaks it for good; a
/// broken lineage never grows again and a later frame starts a new one.
#[derive(Clone)]
pub struct Presentation {
    pub generation: u64,
    pub kind: PresentationKind,
    state: Arc<AtomicU8>,
    hint_paint: Arc<Mutex<HintPaint>>,
    staged_wake: Option<Arc<dyn Fn() + Send + Sync>>,
    lineage: Arc<AtomicU64>,
    /// Byte length of this frame's own text.
    len: u64,
}

impl std::fmt::Debug for Presentation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Presentation")
            .field("generation", &self.generation)
            .field("kind", &self.kind)
            .field("status", &self.status())
            .finish()
    }
}

impl Presentation {
    pub fn pending(generation: u64, kind: PresentationKind) -> Self {
        Self {
            generation,
            kind,
            state: Arc::new(AtomicU8::new(0)),
            hint_paint: Arc::new(Mutex::new(HintPaint::None)),
            staged_wake: None,
            lineage: Arc::new(AtomicU64::new(0)),
            len: 0,
        }
    }
    const STAGED: u8 = 1;
    const DRAWN: u8 = 2;
    const FAILED: u8 = 4;
    const REVOKED: u8 = 8;
    /// Replaced by a continuation: never painted again, revoked for every status reader, lineage intact.
    const SUPERSEDED: u8 = 16;
    const BROKEN: u64 = 1 << 63;
    const LEN: u64 = !Self::BROKEN;

    /// Byte length of the text this frame draws: what its acknowledged paint confirms for its lineage.
    pub fn with_text_len(mut self, len: usize) -> Self {
        self.len = (len as u64).min(Self::LEN);
        self
    }

    /// Join `previous`'s lineage when it is of the same kind and not broken; otherwise keep a new one of its own.
    pub fn continuing(mut self, previous: &Presentation) -> Self {
        if previous.kind == self.kind && previous.lineage.load(Ordering::Acquire) & Self::BROKEN == 0 {
            self.lineage = previous.lineage.clone();
        }
        self
    }

    /// Both frames belong to one lineage.
    pub fn shares_lineage(&self, other: &Presentation) -> bool {
        Arc::ptr_eq(&self.lineage, &other.lineage)
    }

    /// A continuation took this frame's place: it is not painted any more and reads as revoked, while the text its
    /// lineage has already shown stays confirmed. A paint already under way may still finish and acknowledge.
    pub fn supersede(&self) {
        self.state.fetch_or(Self::SUPERSEDED, Ordering::AcqRel);
    }

    /// Break the lineage for good, whatever it has shown.
    pub fn break_lineage(&self) {
        self.lineage.fetch_or(Self::BROKEN, Ordering::AcqRel);
    }

    /// The pixels on screen left it, or may have, without a revocation of this frame: break the lineage if it vouches
    /// for any of them. One that has shown nothing yet keeps going, since the pixels that left were not its own (every
    /// lineage but the newest receipt's is broken when a frame that does not continue it takes its place); its next
    /// acknowledged paint confirms only what that paint puts on screen.
    pub fn retract_shown(&self) {
        let mut word = self.lineage.load(Ordering::Acquire);
        while word & Self::LEN != 0 && word & Self::BROKEN == 0 {
            match self.lineage.compare_exchange_weak(word, word | Self::BROKEN, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return,
                Err(now) => word = now,
            }
        }
    }

    /// Withdrawn for real: revoked or failed, as opposed to only superseded.
    pub fn withdrawn(&self) -> bool {
        self.state.load(Ordering::Acquire) & (Self::FAILED | Self::REVOKED) != 0
    }

    /// Superseded while its paint never started: its command left the screen exactly as it was.
    pub fn skipped_for_continuation(&self) -> bool {
        let committed = self.hint_paint.lock().unwrap_or_else(|e| e.into_inner());
        let state = self.state.load(Ordering::Acquire);
        *committed == HintPaint::None && state & Self::SUPERSEDED != 0 && state & (Self::FAILED | Self::REVOKED) == 0
    }

    /// How much of the offer the keyboard may treat as seen, for the hook: `usize::MAX` while this frame itself is
    /// visible; else the byte length its lineage has shown, while the lineage is unbroken; else nothing. Atomic loads
    /// only.
    pub fn visible_len(&self) -> Option<usize> {
        if self.status() == PresentationStatus::Visible {
            return Some(usize::MAX);
        }
        let word = self.lineage.load(Ordering::Acquire);
        let len = (word & Self::LEN).min(self.len);
        (word & Self::BROKEN == 0 && len > 0).then(|| usize::try_from(len).unwrap_or(usize::MAX))
    }

    /// Raise the lineage to this frame's length, given the state before its last staged/drawn bit. A superseded frame
    /// counts only with its own paint on record: its command may have been dropped unpainted. The broken mark and
    /// the length share one word, so a revocation that lands after these checks still wins: the exchange fails once
    /// the mark is set.
    fn confirm_lineage(&self, state: u8) {
        if state & (Self::FAILED | Self::REVOKED) != 0 {
            return;
        }
        if state & Self::SUPERSEDED != 0 && *self.hint_paint.lock().unwrap_or_else(|e| e.into_inner()) == HintPaint::None {
            return;
        }
        let mut word = self.lineage.load(Ordering::Acquire);
        while word & Self::BROKEN == 0 && word < self.len {
            match self.lineage.compare_exchange_weak(word, self.len, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return,
                Err(now) => word = now,
            }
        }
    }

    #[cfg(windows)]
    pub(crate) fn with_staged_wake(mut self, wake: impl Fn() + Send + Sync + 'static) -> Self {
        self.staged_wake = Some(Arc::new(wake));
        self
    }

    /// Runtime calls this only after the candidate snapshot and this exact receipt
    /// have been queued to the hook. Native drawing waits for this handoff too.
    pub fn stage(&self) {
        let old = self.state.fetch_or(Self::STAGED, Ordering::AcqRel);
        if old & Self::DRAWN != 0 {
            self.confirm_lineage(old);
        }
        if old & Self::STAGED == 0
            && let Some(wake) = &self.staged_wake
        {
            wake();
        }
    }
    pub fn staged(&self) -> bool {
        self.state.load(Ordering::Acquire) & Self::STAGED != 0
    }

    /// Layout may run long after dequeue. Re-check at the final paint boundary;
    /// a command retired during layout must not turn into an unsafe fallback.
    pub fn can_render(&self) -> bool {
        let state = self.state.load(Ordering::Acquire);
        state & Self::STAGED != 0 && state & (Self::FAILED | Self::REVOKED | Self::SUPERSEDED) == 0
    }

    /// Serialize only the final physical paint with input retirement. Fitting
    /// and layout run outside this guard. Failed/partial paint is unsafe.
    pub fn paint_hint<T, E>(&self, inline: bool, paint: impl FnOnce() -> Result<T, E>) -> Option<Result<T, E>> {
        let mut committed = self.hint_paint.lock().unwrap_or_else(|e| e.into_inner());
        if !self.can_render() { return None; }
        *committed = HintPaint::Unsafe;
        let result = paint();
        if result.is_ok() && inline { *committed = HintPaint::Inline; }
        // A failed or partial paint leaves no pixels the lineage can vouch for.
        if result.is_err() { self.break_lineage(); }
        Some(result)
    }

    /// A pending command cannot paint after this returns. If its physical
    /// commit won, report that exact outcome rather than lagging frame feedback.
    pub fn retire_hint_for_input(&self) -> HintPaint {
        let committed = self.hint_paint.lock().unwrap_or_else(|e| e.into_inner());
        self.revoke();
        *committed
    }

    pub fn status(&self) -> PresentationStatus {
        let state = self.state.load(Ordering::Acquire);
        if state & (Self::REVOKED | Self::SUPERSEDED) != 0 {
            PresentationStatus::Revoked
        } else if state & Self::FAILED != 0 {
            PresentationStatus::Failed
        } else if state & (Self::STAGED | Self::DRAWN) == (Self::STAGED | Self::DRAWN) {
            PresentationStatus::Visible
        } else {
            PresentationStatus::Pending
        }
    }
    /// The renderer's acknowledgement. Only a confirmed paint of this exact staged frame raises its lineage; a
    /// superseded frame may, a revoked or failed one never does.
    pub fn complete(&self, visible: bool) {
        if !visible {
            self.fail();
            return;
        }
        let old = self.state.fetch_or(Self::DRAWN, Ordering::AcqRel);
        if old & Self::STAGED != 0 {
            self.confirm_lineage(old);
        }
    }
    /// The lineage breaks first, so no reader sees its length after this returns.
    pub fn fail(&self) {
        self.break_lineage();
        self.state.fetch_or(Self::FAILED, Ordering::AcqRel);
    }
    pub fn revoke(&self) {
        self.break_lineage();
        self.state.fetch_or(Self::REVOKED, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hidden_generation_cannot_be_revived_by_late_success() {
        let first = Presentation::pending(1, PresentationKind::Hint);
        first.revoke();
        first.complete(true);
        assert_eq!(first.status(), PresentationStatus::Revoked);
        let next = Presentation::pending(2, PresentationKind::List);
        next.complete(true);
        assert_eq!(first.status(), PresentationStatus::Revoked);
    }
    #[test]
    fn redraw_failure_revokes_an_acknowledged_frame() {
        let receipt = Presentation::pending(1, PresentationKind::Fix);
        receipt.stage();
        receipt.complete(true);
        receipt.fail();
        assert_eq!(receipt.status(), PresentationStatus::Failed);
    }
}

#[cfg(test)]
mod handoff_tests {
    use super::*;
    #[test]
    fn input_revocation_during_layout_blocks_both_inline_and_panel_results() {
        for panel in [false, true] {
            let candidate = Presentation::pending(2, PresentationKind::Hint);
            candidate.stage();
            assert!(candidate.can_render());
            // A key arrives after dequeue, while actual layout chooses its mode.
            let actual_panel = panel;
            candidate.revoke();
            let mut painted = Vec::new();
            if candidate.can_render() { painted.push(actual_panel); }
            assert!(painted.is_empty(), "neither result may paint after input retires the pending command");
            candidate.complete(true);
            assert!(!candidate.can_render(), "a late completion cannot reopen the render gate");
        }
    }
    #[test]
    fn actual_paint_outcome_and_input_retirement_share_one_commit_boundary() {
        for inline in [false, true] {
            let candidate = Presentation::pending(2, PresentationKind::Hint);
            candidate.stage();
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let painter = candidate.clone();
            let painting = std::thread::spawn(move || painter.paint_hint(inline, || {
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Ok::<(), ()>(())
            }));
            entered_rx.recv().unwrap();
            let retiring = candidate.clone();
            let (retired_tx, retired_rx) = std::sync::mpsc::channel();
            let input = std::thread::spawn(move || retired_tx.send(retiring.retire_hint_for_input()).unwrap());
            assert!(retired_rx.recv_timeout(std::time::Duration::from_millis(20)).is_err(),
                "retirement cannot race between the paint check and its physical commit");
            release_tx.send(()).unwrap();
            assert_eq!(painting.join().unwrap(), Some(Ok(())));
            assert_eq!(retired_rx.recv().unwrap(), if inline { HintPaint::Inline } else { HintPaint::Unsafe });
            input.join().unwrap();
            assert!(candidate.paint_hint(inline, || Ok::<(), ()>(())).is_none(), "no later paint may follow retirement");
        }
    }
    #[test]
    fn render_finishing_before_staging_never_exposes_transient_visible() {
        let receipt = Presentation::pending(1, PresentationKind::Hint);
        receipt.complete(true);
        assert_eq!(receipt.status(), PresentationStatus::Pending);
        receipt.stage();
        assert_eq!(receipt.status(), PresentationStatus::Visible);
    }
    #[test]
    fn failure_or_revocation_wins_both_handoff_orders() {
        for stage_first in [true, false] {
            for revoke in [true, false] {
                let receipt = Presentation::pending(1, PresentationKind::List);
                if stage_first {
                    receipt.stage();
                }
                receipt.complete(true);
                if revoke {
                    receipt.revoke();
                } else {
                    receipt.fail();
                }
                receipt.stage();
                receipt.complete(true);
                assert_eq!(
                    receipt.status(),
                    if revoke {
                        PresentationStatus::Revoked
                    } else {
                        PresentationStatus::Failed
                    }
                );
            }
        }
    }
}

#[cfg(test)]
mod lineage_tests {
    use super::*;

    fn shown(generation: u64, len: usize) -> Presentation {
        let receipt = Presentation::pending(generation, PresentationKind::Hint).with_text_len(len);
        receipt.stage();
        receipt.complete(true);
        receipt
    }

    fn next(previous: &Presentation, generation: u64, len: usize) -> Presentation {
        let receipt = Presentation::pending(generation, PresentationKind::Hint).with_text_len(len).continuing(previous);
        assert!(receipt.shares_lineage(previous));
        previous.supersede();
        receipt.stage();
        receipt
    }

    #[test]
    fn a_continuation_keeps_what_its_lineage_showed_and_never_more() {
        let first = shown(1, 10);
        assert_eq!(first.visible_len(), Some(usize::MAX), "its own visible receipt: all of it, as before");
        let growing = next(&first, 2, 19);
        assert_eq!(growing.status(), PresentationStatus::Pending);
        assert_eq!(first.status(), PresentationStatus::Revoked, "status readers see the superseded frame as revoked");
        assert!(!first.can_render());
        assert_eq!(growing.visible_len(), Some(10));
        assert_eq!(first.visible_len(), Some(10));
        growing.complete(true);
        assert_eq!(growing.visible_len(), Some(usize::MAX));
        assert_eq!(first.visible_len(), Some(10), "a frame never vouches past its own text");
        let fresh = Presentation::pending(3, PresentationKind::Hint).with_text_len(4);
        fresh.stage();
        assert_eq!(fresh.visible_len(), None, "a frame of its own lineage has shown nothing yet");
        let fix = Presentation::pending(4, PresentationKind::Fix).continuing(&growing);
        assert!(!fix.shares_lineage(&growing), "another kind never continues a hint");
    }

    #[test]
    fn superseded_during_its_paint_then_acknowledged_raises_and_a_skipped_paint_does_not() {
        let first = shown(1, 10);
        let painted = next(&first, 2, 19);
        assert!(painted.paint_hint(true, || Ok::<(), ()>(())).unwrap().is_ok());
        let latest = next(&painted, 3, 27);
        assert!(!painted.skipped_for_continuation());
        painted.complete(true);
        assert_eq!(latest.visible_len(), Some(19), "pixels committed before the supersession still count");

        let first = shown(1, 10);
        let skipped = next(&first, 2, 19);
        let latest = next(&skipped, 3, 27);
        assert!(skipped.paint_hint(true, || Ok::<(), ()>(())).is_none());
        assert!(skipped.skipped_for_continuation(), "the renderer does not acknowledge it");
        assert_eq!(latest.visible_len(), Some(10));
    }

    #[test]
    fn revocation_failure_or_failed_paint_of_any_member_breaks_the_lineage_and_the_next_one_starts_anew() {
        for how in ["revoke old", "revoke new", "fail", "complete false", "failed paint"] {
            let first = shown(1, 10);
            let growing = next(&first, 2, 19);
            match how {
                "revoke old" => first.revoke(),
                "revoke new" => growing.revoke(),
                "fail" => growing.fail(),
                "complete false" => first.complete(false),
                "failed paint" => assert!(growing.paint_hint(true, || Err::<(), ()>(())).unwrap().is_err()),
                _ => unreachable!(),
            }
            assert_eq!(growing.visible_len(), None, "{how}");
            growing.complete(true);
            let later = Presentation::pending(3, PresentationKind::Hint).with_text_len(27).continuing(&growing);
            later.stage();
            assert!(!later.shares_lineage(&growing), "{how}: a broken lineage is never continued");
            assert_eq!(later.visible_len(), None, "{how}");
            later.complete(true);
            let after = next(&later, 4, 30);
            assert_eq!(after.visible_len(), Some(27), "{how}: the new lineage gives a bound again");
        }
    }

    #[test]
    fn retracting_breaks_only_a_lineage_that_has_shown_something() {
        let unseen = Presentation::pending(1, PresentationKind::Hint).with_text_len(10);
        unseen.stage();
        unseen.retract_shown();
        let growing = Presentation::pending(2, PresentationKind::Hint).with_text_len(19).continuing(&unseen);
        assert!(growing.shares_lineage(&unseen), "nothing it vouched for left the screen");
        let first = shown(1, 10);
        let growing = next(&first, 2, 19);
        growing.retract_shown();
        assert_eq!(growing.visible_len(), None);
    }

    #[test]
    fn the_bound_never_exceeds_the_frame_that_reports_it() {
        let first = shown(1, 10);
        let shorter = next(&first, 2, 6);
        assert_eq!(shorter.visible_len(), Some(6));
    }

    #[test]
    fn no_read_after_revoke_returns_a_bound_whatever_late_acknowledgements_arrive() {
        for _ in 0..500 {
            let first = shown(1, 10);
            let middle = next(&first, 2, 19);
            let latest = next(&middle, 3, 27);
            let (started_tx, started) = std::sync::mpsc::channel();
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let late = {
                let (middle, latest, stop) = (middle.clone(), latest.clone(), stop.clone());
                std::thread::spawn(move || {
                    started_tx.send(()).unwrap();
                    while !stop.load(Ordering::Acquire) {
                        middle.complete(true);
                        latest.stage();
                        latest.complete(true);
                    }
                })
            };
            started.recv().unwrap();
            latest.revoke();
            for _ in 0..200 {
                for member in [&first, &middle, &latest] {
                    assert_eq!(member.visible_len(), None, "a bound after revoke() returned");
                }
            }
            stop.store(true, Ordering::Release);
            late.join().unwrap();
            for member in [&first, &middle, &latest] {
                assert_eq!(member.visible_len(), None);
            }
        }
    }
}

#[cfg(test)]
mod late_ack_tests {
    use super::*;

    #[test]
    fn a_late_acknowledgement_of_a_superseded_frame_without_its_paint_on_record_confirms_nothing() {
        let first = Presentation::pending(1, PresentationKind::Hint).with_text_len(10);
        first.stage();
        let growing = Presentation::pending(2, PresentationKind::Hint).with_text_len(19).continuing(&first);
        first.supersede();
        growing.stage();
        first.complete(true);
        assert_eq!(growing.visible_len(), None);
    }
}
