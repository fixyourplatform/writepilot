//! A finite visible suggestion retained in RAM; contains no old request or presentation authority.
use super::*;

pub struct SuspendedSuggestion {
    field: Field,
    shown: Shown,
    forced: bool,
    origin: usize,
}
impl SuspendedSuggestion {
    /// Allocated UTF-8 string storage; used only for RAM budget accounting.
    pub fn bytes(&self) -> usize {
        let f = &self.field;
        [
            &f.app,
            &f.element_name,
            &f.class_name,
            &f.framework_id,
            &f.automation_id,
            &f.before,
            &f.after,
            &f.selected,
            &self.shown.full,
        ]
        .into_iter()
        .map(String::capacity)
        .sum::<usize>()
            + f.domain.as_ref().map_or(0, String::capacity)
    }
}
fn bounded_field(f: &Field) -> bool {
    f.readable && !f.read_only && !f.password && !f.composing && !f.has_selection
        && f.selected.is_empty() && !f.access.elevated
        // At the native context limits an equal suffix cannot prove an equal logical caret.
        && f.before.chars().count() < 16_000 && f.after.chars().count() < 1000
}
impl Suggester {
    pub fn suspend_suggestion(&self) -> Option<SuspendedSuggestion> {
        let cur = self.cur.as_ref()?;
        let shown = self.shown.as_ref()?;
        if !bounded_field(&cur.field)
            || !shown.visible
            || shown.rest().trim().is_empty()
            || shown.claimed != shown.consumed
            || shown.pending_space
            || self.rewriting
            || self.offer.is_some()
            || self.lab.is_some()
            || !self.inserted.is_empty()
        {
            return None;
        }
        let mut shown = shown.clone();
        shown.closed_snapshot = true;
        Some(SuspendedSuggestion {
            field: cur.field.clone(),
            shown,
            forced: cur.forced,
            origin: cur.origin,
        })
    }

    /// The caller separately proves window lifetime. A miss leaves ordinary on_field behavior untouched.
    pub fn resume_suggestion(
        &mut self,
        field: Field,
        snapshot: SuspendedSuggestion,
        now: u64,
    ) -> Option<Vec<Effect>> {
        let field = editor_field(agent_field(field));
        if !bounded_field(&field)
            || field != snapshot.field
            || self.rewriting
            || self.silence_for(&field, snapshot.forced, now).is_some()
        {
            return None;
        }
        let mut fx = Vec::new();
        self.note_change(&field, now);
        self.enter(field, now, &mut fx);
        // enter prepares a fresh context. Its not-yet-executed request is superseded by the saved text.
        let unsent = self.request.take();
        fx.retain(
            |effect| !matches!(effect, Effect::Request { ticket, .. } if Some(*ticket) == unsent),
        );
        self.next_ticket += 1;
        let mut shown = snapshot.shown;
        shown.lineage = self.next_ticket;
        shown.visible = true;
        shown.claimed_at = 0;
        if let Some(cur) = self.cur.as_mut() {
            cur.forced = snapshot.forced;
            cur.origin = snapshot.origin;
            cur.asked_for = Some(cur.base.clone());
        }
        self.silence = None;
        self.key_typed = false;
        self.held = None;
        self.validated_at = now;
        self.refresh_check();
        fx.push(Effect::Show {
            text: shown.rest().to_owned(),
        });
        self.shown = Some(shown);
        Some(fx)
    }
}
