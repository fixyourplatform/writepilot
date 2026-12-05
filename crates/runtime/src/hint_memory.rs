//! Bounded, non-serialized hints for specific live windows/fields. No geometry or input authority.
use std::collections::VecDeque;
use writepilot_core::suggest::SuspendedSuggestion;
use writepilot_field::{Reading, SourceLease, Target};

struct Entry {
    id: u64,
    target: Target,
    lease: SourceLease,
    snapshot: SuspendedSuggestion,
    bytes: usize,
}
#[derive(Default)]
pub(crate) struct HintMemory {
    entries: VecDeque<Entry>,
    next_id: u64,
}
impl HintMemory {
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }
    fn prune(&mut self) {
        self.entries.retain(|entry| entry.lease.is_current());
    }
    pub(crate) fn park(&mut self, reading: &Reading, snapshot: SuspendedSuggestion) -> Option<u64> {
        self.prune();
        self.entries.retain(|entry| entry.target != reading.target);
        let lease = reading
            .source_lease
            .as_ref()
            .filter(|lease| lease.is_current())?;
        if !reading.resume_context_complete || reading.text_bounds != "field" {
            return None;
        }
        let bytes = snapshot
            .bytes()
            .saturating_add(reading.target.element_id.capacity().saturating_mul(4));
        if bytes > 2 * 1024 * 1024 {
            return None;
        }
        while self.entries.len() >= 16
            || self.entries.iter().map(|entry| entry.bytes).sum::<usize>() + bytes > 2 * 1024 * 1024
        {
            self.entries.pop_front();
        }
        self.next_id = self.next_id.checked_add(1)?;
        let id = self.next_id;
        self.entries.push_back(Entry {
            id,
            target: reading.target.clone(),
            lease: lease.clone(),
            snapshot,
            bytes,
        });
        Some(id)
    }
    pub(crate) fn take(&mut self, reading: &Reading) -> Option<(u64, SuspendedSuggestion)> {
        self.prune();
        let index = self
            .entries
            .iter()
            .position(|entry| entry.target == reading.target)?;
        let entry = self.entries.remove(index)?;
        if !reading.resume_context_complete
            || reading.text_bounds != "field"
            || reading.source_lease.as_ref() != Some(&entry.lease)
        {
            return None;
        }
        Some((entry.id, entry.snapshot))
    }
}
