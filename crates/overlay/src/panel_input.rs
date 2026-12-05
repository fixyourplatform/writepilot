//! Best-effort input clear admission for the exact physically visible hint panel.
//! The keyboard producer reads atomics and posts a message; it never waits for paint.
#[cfg(any(windows, test))]
use crate::{Presentation, PresentationKind};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
pub struct PanelInput {
    /// generation << 1 | queued. Visibility and ownership change in one CAS.
    state: AtomicU64,
}

impl PanelInput {
    /// Single renderer writer. Zero denotes hidden/inline/fix/unknown pixels.
    /// Unrepresentable generations disable only this optional fast path.
    pub fn publish(&self, generation: Option<u64>) {
        let next = generation.and_then(Self::tag).unwrap_or(0);
        // A producer can only set the low bit; it never changes the generation.
        // Preserve an already queued request when repainting the same panel.
        if self.state.load(Ordering::Acquire) & !1 != next { self.state.store(next, Ordering::Release); }
    }

    fn tag(generation: u64) -> Option<u64> { generation.checked_mul(2).filter(|tag| *tag != 0) }

    pub fn matches(&self, generation: u64) -> bool {
        Self::tag(generation).is_some_and(|tag| self.state.load(Ordering::Acquire) & !1 == tag)
    }

    #[cfg(any(windows, test))]
    /// An earlier runtime hide can revoke the receipt while these exact pixels
    /// are still visible. A different published generation retains ownership.
    pub(crate) fn retire_rendered(&self, generation: u64, published: Option<&Presentation>) -> bool {
        if !self.matches(generation) {
            return false;
        }
        if let Some(receipt) = published {
            if receipt.generation != generation || receipt.kind != PresentationKind::Hint {
                return false;
            }
            receipt.revoke();
        }
        true
    }

    fn claim(&self, generation: u64) -> bool {
        Self::tag(generation).is_some_and(|tag|
            self.state.compare_exchange(tag, tag | 1, Ordering::AcqRel, Ordering::Acquire).is_ok())
    }

    /// Duplicate keys coalesce. A refused post can be retried by the next key.
    pub fn request(&self, generation: u64, post: impl FnOnce(u64) -> bool) -> bool {
        if !self.claim(generation) { return false; }
        if post(generation) { true } else {
            if let Some(tag) = Self::tag(generation) {
                let _ = self.state.compare_exchange(tag | 1, tag, Ordering::AcqRel, Ordering::Acquire);
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posted_clear_retires_current_panel_after_runtime_takes_its_receipt() {
        let panel = PanelInput::default();
        let receipt = Presentation::pending(7, PresentationKind::Hint);
        receipt.stage();
        receipt.complete(true);
        let mut published = Some(receipt);
        panel.publish(Some(7));
        assert!(panel.request(7, |_| true));

        // The runtime fallback can revoke the receipt and queue its ordinary hide
        // before the renderer handles the already-posted panel message.
        published.take().unwrap().revoke();

        assert!(panel.retire_rendered(7, published.as_ref()),
            "the panel's exact pixels still belong to generation 7");
    }

    #[test]
    fn posted_clear_cannot_retire_a_replacement_panel_or_its_pending_receipt() {
        let panel = PanelInput::default();
        panel.publish(Some(7));
        assert!(panel.request(7, |_| true));

        let next = Presentation::pending(8, PresentationKind::Hint);
        assert!(!panel.retire_rendered(7, Some(&next)));
        assert_eq!(next.status(), crate::PresentationStatus::Pending);

        panel.publish(Some(8));
        assert!(!panel.retire_rendered(7, None));
        next.stage();
        next.complete(true);
        assert!(panel.request(8, |_| true));
        assert!(panel.retire_rendered(8, Some(&next)));
        assert_eq!(next.status(), crate::PresentationStatus::Revoked);
    }
    #[test]
    fn only_exact_visible_panel_requests_and_old_messages_cannot_clear_a_replacement() {
        let state = PanelInput::default();
        assert!(!state.request(1, |_| panic!("not shown")));
        state.publish(Some(7));
        assert!(!state.request(6, |_| panic!("foreign generation")));
        assert!(state.request(7, |g| { assert_eq!(g, 7); true }));
        assert!(!state.request(7, |_| panic!("duplicate")));
        state.publish(Some(8));
        assert!(!state.matches(7), "renderer must refuse the delayed clear for A after showing B");
        state.publish(None);
        assert!(!state.request(8, |_| panic!("inline/hidden/fix")));
        state.publish(Some(u64::MAX));
        assert!(!state.request(u64::MAX, |_| panic!("overflow disables fast path")));
    }
    #[test]
    fn post_failure_is_fail_open_and_retryable() {
        let state = PanelInput::default(); state.publish(Some(9));
        assert!(!state.request(9, |_| false));
        assert!(state.matches(9), "request failure cannot hide or revoke anything");
        assert!(state.request(9, |_| true));
    }
    #[test]
    fn stale_a_claim_after_b_publication_cannot_lose_bs_clear_request() {
        let state = PanelInput::default(); state.publish(Some(7));
        assert!(state.matches(7)); // A producer is paused after its visibility read.
        state.publish(Some(8));
        let _stale_claim = state.claim(7);
        assert!(state.request(8, |_| true), "an obsolete claim must not strand B behind a discarded A message");
    }
    #[test]
    fn a_failed_old_post_cannot_release_an_already_queued_b_request() {
        let state = PanelInput::default(); state.publish(Some(7));
        assert!(!state.request(7, |_| {
            state.publish(Some(8));
            assert!(state.request(8, |_| true));
            false // A returns late with Post failure, after B acquired its own queue slot.
        }));
        assert!(!state.request(8, |_| panic!("B still owns its successful queued request")));
    }
}
