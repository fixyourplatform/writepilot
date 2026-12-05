//! The loop against a simulated desktop: a field that holds text, a hook that decides keys with the real
//! `KeyGate`, an engine whose replies the test sends, a window that records what it is told. The clock is the test's.

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};

use writepilot_core::hardware::Power;
use writepilot_core::keys::{RewritePass, 
    CTRL, Chord, Command, Decision, KeyEvent, KeyGate, KeySnapshot, Mods, NO_MODS, RECHECK_MS, SCAN_D, SCAN_TAB,
};
use writepilot_core::labs::{LabFeature, ShowMode};
use writepilot_core::personal::profile::Writing;
use writepilot_core::personal::record::Sample;
use writepilot_core::protocol::{Alternative, Outcome};
use writepilot_core::select::Accelerator;
use writepilot_core::stats::{Count, Day, MemoryStats, StatsStore};
use writepilot_core::suggest::ListKind;
use writepilot_core::suggest::{Field, RewriteAccess};
use writepilot_core::supervisor::{EngineState, Event};
use writepilot_field::{Font, Geometry, Level, Reading, Rect as FieldRect, Target, Timings};
use writepilot_hook::{HookEvent, InputError};
use writepilot_replace::{Capture, Confirmation, Outcome as ReplaceOutcome, Refusal, fingerprint};

use super::{Orchestrator, Services};
use crate::{
    ContextSource, DataStore, Engine, EngineStatus, FieldKey, FieldSource, IconButton, IconClick,
    InputAction, KeyHook, ListFrame, Placement, PowerSource, Rect, RuntimeEvent, Settings, StoreStatus, SuggestionFrame,
    SuggestionView,
};

const SCAN_LETTER: u16 = 0x1E;
const SCAN_BACKSPACE: u16 = 0x0E;

#[derive(Default)]
struct World {
    hint_trace: Vec<(u64, u64, crate::HintTrace, Option<u64>)>,
    /// The window the real hook would sample in front for the next key; `None` as before.
    front: Option<writepilot_core::keys::RewriteSource>,
    /// Every Rewrite source the loop gave the hook, in order.
    rewrite_sources: Vec<Option<writepilot_core::keys::RewriteSource>>,
    input_panel: Arc<overlay::panel_input::PanelInput>,
    panel_clear_requested: Arc<std::sync::atomic::AtomicU64>,
    app: String,
    element: u64,
    focus: isize,
    source_lease: Option<writepilot_field::SourceLease>,
    native_preview_available: bool,
    native_preview_calls: usize,
    /// How many times the runtime took the hint drawn in the host field (and our blank lines) out of it.
    preview_clears: usize,
    context_incomplete: bool,
    before: String,
    after: String,
    access: RewriteAccess,
    has_selection: bool,
    seq: u64,
    gate: KeyGate,
    presentation_checks: Option<writepilot_hook::PresentationChecks>,
    published: usize,
    read_requests: usize,
    inserted: Vec<String>,
    to_app: Vec<u16>,
    suggests: Vec<(u64, String)>,
    cancels: Vec<u64>,
    next_id: u64,
    pending: VecDeque<Event>,
    view: Option<SuggestionFrame>,
    /// Hides without the fade-out ([`SuggestionView::hide_at_once`]).
    at_once: usize,
    shows: Vec<String>,
    /// Requests other than suggestions: ("alts", typed) or ("rewrite", text), with the engine's number.
    labs: Vec<(u64, &'static str, String)>,
    /// `max_tokens` of every engine Rewrite request, in order.
    rewrite_limits: Vec<u32>,
    rewrite_instructions: Vec<String>,
    fix: Option<(String, String)>,
    list: Option<ListFrame>,
    /// The stable start of each suggestion request, in order.
    stables: Vec<String>,
    /// The selected text Rewrite captures.
    selected: String,
    rewrite_original_caret: Option<usize>,
    /// Texts Rewrite put into the field.
    replaced: Vec<String>,
    /// Screen captures asked for: ticket, area, language of the rule.
    captures: Vec<(u64, Rect, Option<String>)>,
    clipboard_reads: Vec<FieldKey>,
    on_battery: bool,
    store: MemStore,
    /// Cloud Rewrite requests: number and data text; and the cancelled numbers.
    cloud: Vec<(u64, String)>,
    cloud_cancels: Vec<u64>,
    /// The stable start of each alternatives request, in order.
    alts_stables: Vec<String>,
    /// The field tells neither its caret nor its own rectangle.
    no_geometry: bool,
    draw_pending: bool,
    placement_proof: Option<crate::view::HintPlacementProof>,
    painted_hint: Option<(u64, Placement)>,
    /// The renderer drew the panel sharing no pixel with the field (`overlay::Frame::input_safe`).
    panel_clear_of_field: bool,
    acceptance_pending: bool,
    accept_jobs: VecDeque<crate::acceptance::AcceptRequest>,
    accept_results: Vec<crate::acceptance::AcceptResult>,
    accept_sequence: u64,
    accept_lease: Option<writepilot_hook::AcceptLease>,
    accept_key: Option<Chord>,
    held_tabs: usize,
    transferred_press: bool,
    replay_presses: VecDeque<u16>,
    held_suffix: VecDeque<u16>,
    held_shown_end: Option<usize>,
    probe_events: VecDeque<HookEvent>,
    probe_empty_queue: bool,
    expire_lease_on_capture: bool,
    presentation_sequence: u64,
    presentations: [Option<crate::Presentation>; 3],
    /// The field's window moved by this many pixels (right, down) since the start.
    moved: (i32, i32),
    /// The field's text scrolled by this many pixels (right, down): the caret moves, the field's rectangle does not.
    scrolled: (i32, i32),
    /// What the view was told about screen capture, in order.
    capture: Vec<bool>,
    /// The field names no font.
    no_font: bool,
    /// Typing text fails with this error (the focus is where it was).
    insert_error: Option<InputError>,
    /// Typed text is taken but never shows in the field.
    insert_swallowed: bool,
    /// Pasting refuses with this (nothing pasted): the text is typed instead.
    paste_refusal: Option<Refusal>,
    /// Every list of «Improve Compatibility» given to the hook and to the field reader, in order.
    compat_hook: Vec<Vec<String>>,
    compat_reader: Vec<Vec<String>>,
    /// Where the field icon is, and how many times it was shown or hidden.
    icon: Option<(Rect, u32)>,
    icon_changes: usize,
    clicks: VecDeque<IconClick>,
    /// Rows of the strip clicked with the strip's ticket, for `list_clicks`.
    list_clicks: Vec<(u64, usize)>,
    /// Drops of the dragged strip, for `strip_moves`.
    strip_moves: Vec<(i32, i32)>,
    alt_held: bool,
    /// Replacing refuses with this, as `writepilot_replace::replace` does when it cannot read the field.
    replace_refusal: Option<Refusal>,
    /// The replacement is not confirmed; `true` = the variant is left in the clipboard.
    not_confirmed: Option<bool>,
    /// The loop's input calls in order: `insert:<text>`, `key:<scan>`, `hold:<ms>`, `release`.
    input_log: Vec<String>,
    keys_at_generic_release: Vec<KeySnapshot>,
    offers_at_accept_release: Vec<Option<u64>>,
    reserve_supported: bool,
    wrap_preparation: crate::PreviewPreparation,
    wrap_changed: bool,
    reserve_preparation: crate::PreviewPreparation,
    reserve_changed: bool,
    reserve_calls: Vec<u8>,
    preview_blocked: bool,
    /// Frames the loop drew as continuations of the hint receipt before them.
    continuations: usize,
    unreadable: bool,
    /// The field reader found no text field at the focus.
    no_field: bool,
    accessibility_off: bool,
    accessibility_setup_needed: bool,
    /// A program holds the screen in exclusive full screen.
    fullscreen: bool,
    /// Quiet mode as given to the hook and to the field reader, in order.
    quiet_hook: Vec<bool>,
    quiet_reader: Vec<bool>,
    /// Re-reads asked for after a key went to the application.
    after_key_reads: usize,
    /// How many quiet-mode changes the hook had received at each engine request.
    quiet_hook_at_suggest: Vec<usize>,
}

/// The personalization store in memory.
#[derive(Default)]
struct MemStore {
    texts_error: bool,
    delete_error_after_mutation: bool,
    samples: Vec<(Sample, i64)>,
    generation: i64,
    stats: MemoryStats,
}

type W = Arc<Mutex<World>>;

struct Hook(W);
impl KeyHook for Hook {
    fn set_quiet(&mut self, quiet: bool) {
        self.0.lock().unwrap().quiet_hook.push(quiet);
    }
    fn show_preview(&mut self, _reading: &Reading, text: &str) -> Option<crate::Presentation> {
        let mut w = self.0.lock().unwrap();
        w.native_preview_calls += 1;
        if !w.native_preview_available { return None; }
        w.before.push_str(text);
        Some(crate::Presentation::pending(999, crate::PresentationKind::Hint))
    }

    fn clear_preview(&mut self) { self.0.lock().unwrap().preview_clears += 1; }
    fn preview_blocks_presentation(&self, _reading: &Reading) -> bool { self.0.lock().unwrap().preview_blocked }
    fn reservation_supported(&self, _reading: &Reading) -> bool { self.0.lock().unwrap().reserve_supported }
    fn needs_reservation_clearance(&self, _reading: &Reading, lines: u8) -> bool { lines > 0 }
    fn reserve_preview(&mut self, _reading: &Reading, lines: u8, _clearance: Option<overlay::InputClearance>) -> crate::PreviewPreparation {
        let mut w = self.0.lock().unwrap();
        w.reserve_calls.push(lines);
        w.reserve_preparation
    }
    fn poll_preview(&mut self) -> bool { std::mem::take(&mut self.0.lock().unwrap().reserve_changed) }
    fn start_accept(&mut self, request: crate::acceptance::AcceptRequest) {
        self.0.lock().unwrap().accept_jobs.push_back(request);
    }
    fn poll_accept(&mut self) -> Vec<crate::acceptance::AcceptResult> {
        let jobs = {
            let mut w = self.0.lock().unwrap();
            if w.acceptance_pending { Vec::new() } else { w.accept_jobs.drain(..).collect::<Vec<_>>() }
        };
        for request in jobs {
            let result = if !request.cancellation.begin_mutation() { Err(InputError::KeyboardDelayExpired) }
                else { self.paste_text(&request.text, &request.target).map_err(|_| ()).or_else(|_| self.insert_text(&request.text, &request.target)) };
            let mutation = if result.is_ok() { crate::acceptance::MutationRisk::Possible } else { crate::acceptance::MutationRisk::None };
            self.0.lock().unwrap().accept_results.push(crate::acceptance::AcceptResult {
                id: request.id, target: request.target, lease: request.lease,
                outcome: crate::acceptance::AcceptOutcome { mutation, result },
            });
        }
        std::mem::take(&mut self.0.lock().unwrap().accept_results)
    }
    fn accept_lease_valid(&self, lease: writepilot_hook::AcceptLease) -> bool {
        self.0.lock().unwrap().accept_lease == Some(lease)
    }
    fn claim_rewrite_shortcut(&mut self, target: &Target, lease: writepilot_hook::AcceptLease) -> bool {
        let w = self.0.lock().unwrap();
        w.accept_lease == Some(lease) && target.focus == w.focus && target.element == w.element
    }
    fn finish_rewrite_shortcut(&mut self, target: &Target, lease: writepilot_hook::AcceptLease, replay: bool) {
        let target_matches = {
            let w = self.0.lock().unwrap();
            target.focus == w.focus && target.element == w.element
        };
        self.finish_accept(lease, replay && target_matches);
    }
    fn continue_accept(&mut self, _target: writepilot_hook::Target, lease: writepilot_hook::AcceptLease,
        candidate: KeySnapshot, cancel: writepilot_hook::AcceptCancellation) -> bool {
        let mut w = self.0.lock().unwrap();
        if w.accept_lease != Some(lease) || cancel.cancelled() || (w.held_tabs == 0 && !w.probe_empty_queue) {
            return false;
        }
        let offer = candidate.offered.unwrap();
        let (to, space) = offer.words[0];
        let next = if w.held_tabs > 0 && w.held_shown_end.is_none_or(|end| to <= end) {
            w.held_tabs -= 1;
            w.accept_sequence += 1;
            let next = writepilot_hook::AcceptLease { acceptance: w.accept_sequence, ..lease };
            w.accept_lease = Some(next);
            w.transferred_press = true;
            Some((next, Command::AcceptWord { lineage: offer.lineage, from: offer.start, to, space }))
        } else {
            None
        };
        w.probe_events.push_back(HookEvent::AcceptContinuation { previous: lease, next });
        true
    }
    fn start_continuation(&mut self, lease: writepilot_hook::AcceptLease) {
        let mut w = self.0.lock().unwrap();
        assert_eq!(w.accept_lease, Some(lease));
        assert!(std::mem::take(&mut w.transferred_press));
    }
    fn finish_accept(&mut self, lease: writepilot_hook::AcceptLease, replay: bool) {
        let replay_original = {
            let mut w = self.0.lock().unwrap();
            if w.accept_lease != Some(lease) { return; }
            w.accept_lease = None;
            if std::mem::take(&mut w.transferred_press) {
                w.replay_presses.push_back(SCAN_TAB);
                let suffix = std::mem::take(&mut w.held_suffix);
                w.replay_presses.extend(suffix);
                false
            } else {
                replay
            }
        };
        if replay_original { let key = self.0.lock().unwrap().accept_key.take().unwrap_or(Chord::new(SCAN_TAB, NO_MODS)); let _ = self.send_chord(key, &Target { foreground: 1, focus: 10, pid: 7, element: 1, element_id: vec![1] }); }
        self.release_accept_hold();
    }

    fn set_rewrite_source(&mut self, source: Option<writepilot_core::keys::RewriteSource>) {
        let mut w = self.0.lock().unwrap();
        w.gate.set_rewrite_source(source);
        w.rewrite_sources.push(source);
    }
    fn publish(&mut self, snapshot: KeySnapshot) {
        let mut w = self.0.lock().unwrap();
        w.gate.publish(snapshot);
        w.presentation_checks = None;
        w.published += 1;
    }
    fn publish_presented(&mut self, snapshot: KeySnapshot, checks: writepilot_hook::PresentationChecks) {
        let mut w = self.0.lock().unwrap();
        w.gate.publish(snapshot);
        w.presentation_checks = Some(checks);
        w.published += 1;
    }
    fn paste_text(&mut self, text: &str, target: &Target) -> Result<(), Refusal> {
        let mut w = self.0.lock().unwrap();
        if target.focus != w.focus || target.element != w.element {
            return Err(Refusal::TargetChanged("focus".into()));
        }
        if let Some(refusal) = w.paste_refusal.clone() {
            return Err(refusal);
        }
        // input into the field failing fails the paste's Ctrl+V as well; the typed way then tells the error
        if let Some(error) = w.insert_error.as_ref() {
            return Err(Refusal::InputFailed(error.to_string()));
        }
        if !w.insert_swallowed {
            w.before.push_str(text);
        }
        w.inserted.push(text.to_string());
        w.input_log.push(format!("paste:{text}"));
        Ok(())
    }
    fn insert_text(&mut self, text: &str, target: &Target) -> Result<(), InputError> {
        let mut w = self.0.lock().unwrap();
        if target.focus != w.focus || target.element != w.element {
            return Err(InputError::TargetChanged("focus"));
        }
        if let Some(error) = w.insert_error.clone() {
            return Err(error);
        }
        if !w.insert_swallowed {
            w.before.push_str(text);
        }
        w.inserted.push(text.to_string());
        w.input_log.push(format!("insert:{text}"));
        Ok(())
    }
    fn send_chord(&mut self, chord: Chord, _target: &Target) -> Result<(), InputError> {
        let mut w = self.0.lock().unwrap();
        w.to_app.push(chord.scan);
        w.input_log.push(format!("key:{:#x}", chord.scan));
        if chord.scan == SCAN_BACKSPACE {
            w.before.pop();
        }
        if chord.scan == 0xE053 && !w.after.is_empty() {
            w.after.remove(0);
        }
        Ok(())
    }
    /// The selection between `before` and `after`, as `writepilot_replace::capture` reads it.
    fn rewrite_capture(&mut self, target: &Target) -> Result<Capture, Refusal> {
        let mut w = self.0.lock().unwrap();
        if target.focus != w.focus {
            return Err(Refusal::TargetChanged("focus moved".into()));
        }
        if w.expire_lease_on_capture {
            // The native timer dropped the deferred shortcut while the provider was answering.
            w.accept_lease = None;
        }
        let document = format!("{}{}{}", w.before, w.selected, w.after);
        Ok(Capture {
            target: target.clone(),
            selected: w.selected.clone(),
            before: w.before.clone(),
            after: w.after.clone(),
            document_fingerprint: fingerprint(&document),
            document_utf16_len: document.encode_utf16().count(),
            start_utf16: w.before.encode_utf16().count(),
            end_utf16: w.before.encode_utf16().count() + w.selected.encode_utf16().count(),
            multiline: false,
            original_caret_utf16: w.rewrite_original_caret,
        })
    }

    fn rewrite_restore_caret(&mut self, capture: &Capture) {
        let Ok(current) = self.rewrite_capture(&capture.target) else { return; };
        if let Some(caret) = capture.caret_to_restore(&current) {
            let mut w = self.0.lock().unwrap();
            let document = format!("{}{}{}", w.before, w.selected, w.after);
            let char_offset = writepilot_replace::utf16_to_char(&document, caret).unwrap();
            w.before = document.chars().take(char_offset).collect();
            w.after = document.chars().skip(char_offset).collect();
            w.selected.clear();
            w.has_selection = false;
        }
    }
    /// Replaces only when the document is still the captured one, as `writepilot_replace::replace` checks.
    fn rewrite_replace(&mut self, capture: &Capture, text: &str) -> ReplaceOutcome {
        let mut w = self.0.lock().unwrap();
        if let Some(refusal) = w.replace_refusal.clone() {
            return ReplaceOutcome::Refused(refusal);
        }
        if let Some(left) = w.not_confirmed {
            return ReplaceOutcome::NotConfirmed(Confirmation::NotReplaced {
                reason: "the field did not change".into(),
                variant_left_in_clipboard: left,
            });
        }
        let document = format!("{}{}{}", w.before, w.selected, w.after);
        if fingerprint(&document) != capture.document_fingerprint {
            return ReplaceOutcome::Refused(Refusal::TargetChanged(
                "the field changed since the text was captured".into(),
            ));
        }
        w.selected = text.to_string();
        w.replaced.push(text.to_string());
        ReplaceOutcome::Replaced(Confirmation::Replaced)
    }
    fn set_compatibility(&mut self, apps: Vec<String>) {
        self.0.lock().unwrap().compat_hook.push(apps);
    }
    fn hold_keys(&mut self, ms: u64) {
        self.0.lock().unwrap().input_log.push(format!("hold:{ms}"));
    }
    fn release_keys(&mut self) {
        let mut w = self.0.lock().unwrap();
        let keys = w.gate.snapshot().clone();
        w.keys_at_generic_release.push(keys);
        w.input_log.push("release".into());
    }
    fn release_accept_hold(&mut self) {
        let mut w = self.0.lock().unwrap();
        let offered = w.gate.snapshot().offered.as_ref().map(|o| o.lineage);
        w.offers_at_accept_release.push(offered);
        w.input_log.push("accept-release".into());
    }
}

struct Ctx(W);
impl ContextSource for Ctx {
    fn capture_screen(
        &mut self,
        ticket: u64,
        _target: &Target,
        field: Rect,
        language: Option<&str>,
    ) {
        self.0
            .lock()
            .unwrap()
            .captures
            .push((ticket, field, language.map(str::to_string)));
    }
    fn read_clipboard(&mut self, field: FieldKey) {
        self.0.lock().unwrap().clipboard_reads.push(field);
    }
}

struct Cloud(W);
impl crate::CloudRewriter for Cloud {
    fn start(
        &mut self,
        id: u64,
        _settings: &crate::CloudSettings,
        request: &writepilot_core::rewrite::RewriteRequest,
    ) {
        self.0
            .lock()
            .unwrap()
            .cloud
            .push((id, request.text.clone()));
    }
    fn cancel(&mut self, id: u64) {
        self.0.lock().unwrap().cloud_cancels.push(id);
    }
}

struct Battery(W);
impl PowerSource for Battery {
    fn power(&mut self) -> Power {
        if self.0.lock().unwrap().on_battery {
            Power::Battery
        } else {
            Power::Ac
        }
    }
}

struct Store(W);
impl DataStore for Store {
    fn status(&self) -> StoreStatus {
        StoreStatus::Ready
    }
    fn add(&mut self, sample: &Sample, at_unix_s: i64) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .store
            .samples
            .push((sample.clone(), at_unix_s));
        Ok(())
    }
    fn texts(&mut self) -> Result<(Vec<Writing>, i64), String> {
        let w = self.0.lock().unwrap();
        if w.store.texts_error { return Err("synthetic profile reload failure".into()); }
        let texts = w
            .store
            .samples
            .iter()
            .rev()
            .map(|(s, at)| Writing {
                scope: s.scope.clone(),
                text: s.text.clone(),
                created: *at,
            })
            .collect();
        Ok((texts, w.store.generation))
    }
    fn counts(&mut self) -> Result<Vec<(String, u64)>, String> {
        let w = self.0.lock().unwrap();
        let mut out: Vec<(String, u64)> = Vec::new();
        for (s, _) in &w.store.samples {
            match out.iter_mut().find(|(k, _)| *k == s.scope) {
                Some((_, n)) => *n += 1,
                None => out.push((s.scope.clone(), 1)),
            }
        }
        Ok(out)
    }
    fn delete_scope(&mut self, scope: &str) -> Result<u64, String> {
        let mut w = self.0.lock().unwrap();
        let before = w.store.samples.len();
        w.store.samples.retain(|(s, _)| s.scope != scope);
        w.store.generation += 1;
        if w.store.delete_error_after_mutation { return Err("synthetic partial deletion failure".into()); }
        Ok((before - w.store.samples.len()) as u64)
    }
    fn delete_all(&mut self) -> Result<(), String> {
        let mut w = self.0.lock().unwrap();
        w.store.samples.clear();
        w.store.generation += 1;
        if w.store.delete_error_after_mutation { return Err("synthetic partial deletion failure".into()); }
        Ok(())
    }
    fn add_stats(&mut self, day: Day, place: &str, count: Count) -> Result<(), String> {
        self.0.lock().unwrap().store.stats.add(day, place, count);
        Ok(())
    }
    fn stats(&mut self, from: Day, to: Day) -> Result<Vec<(Day, String, Count)>, String> {
        let w = self.0.lock().unwrap();
        let mut out = Vec::new();
        for (day, _) in w.store.stats.by_day(from, to) {
            for (place, count) in w.store.stats.by_place(day, day) {
                out.push((day, place, count));
            }
        }
        Ok(out)
    }
}

struct Reader(W);
impl FieldSource for Reader {
    fn read_now(&mut self) {
        self.0.lock().unwrap().read_requests += 1;
    }
    fn read_after_key(&mut self) {
        let mut w = self.0.lock().unwrap();
        w.read_requests += 1;
        w.after_key_reads += 1;
    }
    fn set_compatibility(&mut self, apps: Vec<String>) {
        self.0.lock().unwrap().compat_reader.push(apps);
    }
    fn set_quiet(&mut self, quiet: bool) {
        self.0.lock().unwrap().quiet_reader.push(quiet);
    }
}

struct Screen(W);
impl crate::FullscreenSource for Screen {
    fn exclusive_fullscreen(&mut self) -> bool {
        self.0.lock().unwrap().fullscreen
    }
}

struct Model(W);
impl Engine for Model {
    fn suggest(&mut self, stable: &str, typed: &str, _max_words: u32) -> u64 {
        let mut w = self.0.lock().unwrap();
        w.next_id += 1;
        let id = w.next_id;
        w.suggests.push((id, typed.to_string()));
        let quiet_changes = w.quiet_hook.len();
        w.quiet_hook_at_suggest.push(quiet_changes);
        w.stables.push(stable.to_string());
        id
    }
    fn score(&mut self, _stable: &str, typed: &str, _words: &[String]) -> u64 {
        let mut w = self.0.lock().unwrap();
        w.next_id += 1;
        let id = w.next_id;
        w.labs.push((id, "score", typed.to_string()));
        id
    }
    fn alts(&mut self, stable: &str, typed: &str, _count: u32) -> u64 {
        let mut w = self.0.lock().unwrap();
        w.next_id += 1;
        let id = w.next_id;
        w.alts_stables.push(stable.to_string());
        w.labs.push((id, "alts", typed.to_string()));
        id
    }
    fn rewrite(&mut self, instruction: &str, text: &str, max_tokens: u32) -> u64 {
        let mut w = self.0.lock().unwrap();
        w.rewrite_limits.push(max_tokens);
        w.rewrite_instructions.push(instruction.into());
        w.next_id += 1;
        let id = w.next_id;
        w.labs.push((id, "rewrite", text.to_string()));
        id
    }
    fn cancel(&mut self, id: u64) {
        self.0.lock().unwrap().cancels.push(id);
    }
    fn poll(&mut self) -> Vec<Event> {
        self.0.lock().unwrap().pending.drain(..).collect()
    }
}

struct View(W);
impl View {
    fn show_frame(&mut self, frame: &SuggestionFrame, continuation: bool) {
        let mut w = self.0.lock().unwrap();
        w.shows.push(frame.text.clone());
        if continuation { w.continuations += 1; }
        w.view = Some(frame.clone());
        Self::track_text(&mut w, crate::PresentationKind::Hint, frame.text.len(), continuation);
        let generation = w.presentations[0].as_ref().unwrap().generation;
        if let Some(proof) = &mut w.placement_proof { proof.track(generation, frame); }
    }
    fn track(w: &mut World, kind: crate::PresentationKind) {
        Self::track_text(w, kind, 0, false);
    }

    /// As the overlay: a continuation joins the unbroken lineage of the hint receipt before it and supersedes it.
    fn track_text(w: &mut World, kind: crate::PresentationKind, len: usize, continuation: bool) {
        let index = kind as usize;
        w.presentation_sequence += 1;
        let mut receipt = crate::Presentation::pending(w.presentation_sequence, kind).with_text_len(len);
        for i in 0..3 {
            if i == index || (i < 2 && index < 2) {
                if let Some(old) = w.presentations[i].take() {
                    if continuation && i == index { receipt = receipt.continuing(&old); }
                    if receipt.shares_lineage(&old) { old.supersede(); } else { old.revoke(); }
                }
            }
        }
        w.presentations[index] = Some(receipt);
    }
}
impl SuggestionView for View {
    fn hint_trace(&mut self, r: &Reading, stage: crate::HintTrace, ticket: Option<u64>) {
        self.0.lock().unwrap().hint_trace.push((r.seq, r.field.element, stage, ticket));
    }

    fn panel_input_clearer(&self) -> Option<crate::PanelInputClearer> {
        let w = self.0.lock().unwrap();
        let state = w.input_panel.clone(); let requested = w.panel_clear_requested.clone();
        Some(Arc::new(move |generation| state.request(generation, |generation| {
            requested.store(generation, std::sync::atomic::Ordering::Release); true
        })))
    }
    fn hint_is_inline(&self) -> bool {
        let w = self.0.lock().unwrap();
        if let Some(proof) = &w.placement_proof {
            let input_safe = w.painted_hint.is_some_and(|(_, placement)| placement == Placement::Inline || w.panel_clear_of_field);
            return proof.keeps_on_input(w.painted_hint.map(|(generation, _)| (generation, crate::PresentationKind::Hint)),
                input_safe, w.painted_hint.is_some());
        }
        !w.draw_pending
            && w.view.as_ref().is_some_and(|frame| frame.placement == Placement::Inline)
    }
    fn prepare_hint_input(&mut self) -> bool {
        let safe = self.hint_is_inline();
        let pending = self.0.lock().unwrap().presentations[0].as_ref()
            .filter(|receipt| receipt.status() != crate::PresentationStatus::Visible).cloned();
        match pending.map(|receipt| receipt.retire_hint_for_input()) {
            Some(overlay::HintPaint::None) => safe,
            Some(overlay::HintPaint::Inline) => true,
            Some(overlay::HintPaint::Unsafe) => false,
            None => self.hint_is_inline(),
        }
    }
    fn prepare_wrap(&mut self, _frame: &SuggestionFrame) -> crate::PreviewPreparation { self.0.lock().unwrap().wrap_preparation }
    fn poll_wrap(&mut self) -> bool { std::mem::take(&mut self.0.lock().unwrap().wrap_changed) }
    fn presentation(&self, kind: crate::PresentationKind) -> Option<crate::Presentation> {
        self.0.lock().unwrap().presentations[kind as usize].clone()
    }

    fn text_width(&mut self, text: &str, _font: &Font, _dpi: u32) -> Option<i32> {
        Some(8 * text.chars().count() as i32)
    }
    fn show(&mut self, frame: &SuggestionFrame) {
        self.show_frame(frame, false);
    }
    fn show_continuation(&mut self, frame: &SuggestionFrame) {
        self.show_frame(frame, true);
    }
    fn hide(&mut self) {
        let mut w = self.0.lock().unwrap();
        w.view = None;
        w.painted_hint = None;
        if let Some(proof) = &mut w.placement_proof { proof.clear(); }
    }
    fn hide_at_once(&mut self) {
        let mut w = self.0.lock().unwrap();
        // Match OverlayView's force clear: a normal hide may have relinquished
        // its logical marker while physical fade pixels still exist.
        w.view = None;
        w.painted_hint = None;
        if let Some(proof) = &mut w.placement_proof { proof.clear(); }
        w.fix = None;
        w.at_once += 1;
    }
    fn show_fix(&mut self, frame: &SuggestionFrame, typed: &str) {
        let mut w = self.0.lock().unwrap();
        w.fix = Some((typed.to_string(), frame.text.clone()));
        Self::track(&mut w, crate::PresentationKind::Fix);
    }
    fn hide_fix(&mut self) {
        self.0.lock().unwrap().fix = None;
    }
    fn show_list(&mut self, frame: &ListFrame) {
        let mut w = self.0.lock().unwrap();
        w.list = Some(frame.clone());
        Self::track(&mut w, crate::PresentationKind::List);
    }
    fn hide_list(&mut self) {
        self.0.lock().unwrap().list = None;
    }
    fn show_icon(&mut self, field: Rect, dpi: u32, _target: &Target) {
        let mut w = self.0.lock().unwrap();
        w.icon = Some((field, dpi));
        w.icon_changes += 1;
    }
    fn hide_icon(&mut self) {
        let mut w = self.0.lock().unwrap();
        w.icon = None;
        w.icon_changes += 1;
    }
    fn icon_clicks(&mut self) -> Vec<IconClick> {
        self.0.lock().unwrap().clicks.drain(..).collect()
    }
    fn list_clicks(&mut self) -> Vec<(u64, usize)> {
        std::mem::take(&mut self.0.lock().unwrap().list_clicks)
    }
    fn strip_moves(&mut self) -> Vec<(i32, i32)> {
        std::mem::take(&mut self.0.lock().unwrap().strip_moves)
    }
    fn alt_held(&self) -> bool {
        self.0.lock().unwrap().alt_held
    }
    fn hide_from_capture(&mut self, hidden: bool) {
        self.0.lock().unwrap().capture.push(hidden);
    }
}

fn services(w: &W) -> Services {
    Services {
        context: Box::new(Ctx(w.clone())),
        power: Box::new(Battery(w.clone())),
        fullscreen: Box::new(Screen(w.clone())),
        cloud: Box::new(Cloud(w.clone())),
        store: Some(Box::new(Store(w.clone()))),
        // 2026-11-12 12:00 UTC
        unix_ms: Box::new(|| 1_762_948_800_000),
    }
}

struct T {
    w: W,
    o: Orchestrator<Hook, Reader, Model, View>,
    events: Receiver<RuntimeEvent>,
    now: u64,
}

fn reading_of(w: &mut World, at_ms: u64) -> Reading {
    w.seq += 1;
    let mut field = Field::text(&w.app, w.element, &w.before, &w.after);
    if w.app.eq_ignore_ascii_case("Telegram.exe") { field.framework_id = "Qt".into(); }
    field.access = w.access;
    field.readable = !w.unreadable;
    field.has_selection = w.has_selection;
    field.selected = w.selected.clone();
    let (dx, dy) = w.moved;
    let (sx, sy) = w.scrolled;
    let caret_x = 100 + dx + sx + 8 * w.before.chars().count() as i32;
    let known = !w.no_geometry;
    Reading {
        seq: w.seq,
        at_ms,
        field,
        geometry: Geometry {
            caret: known.then_some(FieldRect {
                left: caret_x,
                top: 200 + dy + sy,
                right: caret_x + 1,
                bottom: 216 + dy + sy,
            }),
            line: None,
            line_before: None,
            line_step: None,
            element: known.then_some(FieldRect {
                left: 100 + dx,
                top: 190 + dy,
                right: 2000 + dx,
                bottom: 400 + dy,
            }),
            dpi: Some(144),
            font: (!w.no_font).then(|| Font {
                name: Some("Segoe UI".into()),
                points: Some(11.0),
                color: None,
            }),
        },
        target: Target {
            foreground: 1,
            focus: w.focus,
            pid: 7,
            element: w.element,
            element_id: vec![w.element as i32],
        },
        source_lease: w.source_lease.clone(),
        resume_context_complete: !w.context_incomplete,
        level: Level::Uia,
        timings: Timings::default(),
        accessibility_off: w.accessibility_off,
        accessibility_setup_needed: w.accessibility_setup_needed,
        no_field: w.no_field,
        text_bounds: "field",
    }
}

impl T {
    fn new(before: &str) -> T {
        T::with(Settings::default().suggest, before)
    }

    fn with(settings: writepilot_core::suggest::Settings, before: &str) -> T {
        T::full(
            Settings {
                suggest: settings,
                ..Settings::default()
            },
            before,
            Vec::new(),
        )
    }

    /// With the runtime settings and texts already in the store.
    fn full(settings: Settings, before: &str, stored: Vec<Sample>) -> T {
        let w: W = Arc::new(Mutex::new(World {
            app: "notepad.exe".into(),
            element: 1,
            focus: 10,
            before: before.into(),
            // engine numbers apart from the logic's tickets, so a mix-up of the two shows
            next_id: 100,
            store: MemStore {
                samples: stored.into_iter().map(|s| (s, 1_700_000_000)).collect(),
                ..MemStore::default()
            },
            ..World::default()
        }));
        let (tx, events) = channel();
        let services = services(&w);
        let o = Orchestrator::new(
            settings,
            Hook(w.clone()),
            Reader(w.clone()),
            Model(w.clone()),
            View(w.clone()),
            services,
            tx,
        );
        let mut t = T {
            w,
            o,
            events,
            now: 1_000,
        };
        t.o.start();
        t
    }

    fn world(&self) -> std::sync::MutexGuard<'_, World> {
        self.w.lock().unwrap()
    }

    /// The field reader answers: what the field holds now.
    fn read(&mut self) {
        let r = reading_of(&mut self.world(), self.now);
        self.o.on_reading(r, self.now);
        self.render_if_ready();
    }

    fn deliver_probes(&mut self) {
        let events = std::mem::take(&mut self.world().probe_events);
        for event in events { self.o.on_hook(event, self.now); }
    }

    fn replay_released_presses(&mut self) {
        let presses = std::mem::take(&mut self.world().replay_presses);
        for scan in presses {
            self.press(scan, NO_MODS);
        }
    }

    fn wait(&mut self, ms: u64) {
        self.now += ms;
        self.o.on_timer(self.now);
        self.render_if_ready();
    }

    fn render_if_ready(&mut self) {
        if self.world().draw_pending { return; }
        for receipt in self.world().presentations.iter().flatten() { receipt.complete(true); }
        {
            let mut w = self.world();
            if w.placement_proof.is_some() {
                w.painted_hint = w.view.as_ref().and_then(|frame| w.presentations[0].as_ref()
                    .map(|receipt| (receipt.generation, frame.placement)));
            }
        }
        self.o.finish();
    }

    fn new_accept_lease(&mut self) -> writepilot_hook::AcceptLease {
        let mut w = self.world();
        w.accept_sequence += 1;
        let lease = writepilot_hook::AcceptLease { generation: w.accept_sequence, acceptance: w.accept_sequence, deadline_ms: self.now + 1500 };
        w.accept_lease = Some(lease);
        lease
    }

    /// A physical key press and release through the hook's gate.
    fn press(&mut self, scan: u16, mods: Mods) -> Decision {
        let down = KeyEvent {
            scan,
            down: true,
            mods,
            numpad: None,
            own: false,
        };
        let decision = {
            let mut w = self.world();
            let visibility = w.presentation_checks.as_ref().map_or(writepilot_core::keys::PresentationVisibility::ALL, |p| p.visibility_for(1, w.focus, 7));
            let front = w.front;
            w.gate.observe_front(front);
            w.gate.decide_with_visibility(down, self.now, visibility)
        };
        self.world().gate.decide(
            KeyEvent {
                down: false,
                ..down
            },
            self.now,
        );
        match &decision {
            Decision::Swallow(Some(command)) => {
                // the hook owns an awaiting Tab as it owns an accepting one
                let event = if matches!(command, Command::AcceptWord { .. } | Command::AcceptAll { .. } | Command::Pick { .. } | Command::RecheckRewrite { .. } | Command::AwaitHint { .. }) {
                    let lease = self.new_accept_lease();
                    self.world().accept_key = Some(Chord::new(scan, mods));
                    if matches!(command, Command::RecheckRewrite { .. }) {
                        let w = self.world();
                        HookEvent::RewriteCheck { source: Some(writepilot_hook::Target { foreground: 1, focus: w.focus, pid: 7, element_id: vec![w.element as i32] }), lease }
                    } else { HookEvent::AcceptCommand { snapshot: 0, command: command.clone(), lease } }
                } else { HookEvent::Command { snapshot: 0, command: command.clone() } };
                self.o.on_hook(event, self.now);
                self.o.pump_accept(self.now);
                self.render_if_ready();
            },
            Decision::Swallow(None) => {}
            Decision::Pass => {
                self.world().to_app.push(scan);
                if let Some(event) = writepilot_hook::passed_key_event(down, self.now) {
                    self.o.on_hook(event, self.now);
                }
            }
        }
        decision
    }

    /// A letter typed by the user: the field takes it, then the reader reports it.
    fn type_text(&mut self, text: &str) {
        for c in text.chars() {
            self.now += 30;
            assert_eq!(self.press(SCAN_LETTER, NO_MODS), Decision::Pass);
            self.world().before.push(c);
            self.now += 25;
            self.read();
        }
    }

    fn engine(&mut self, event: Event) {
        self.world().pending.push_back(event);
        self.o.pump_engine(self.now);
        self.render_if_ready();
    }

    fn last_id(&self) -> u64 {
        self.world().suggests.last().expect("a request").0
    }

    fn shown(&self) -> Option<String> {
        self.world().view.as_ref().map(|f| f.text.clone())
    }

    fn events(&self) -> Vec<RuntimeEvent> {
        self.events.try_iter().collect()
    }
}

fn done(id: u64, text: &str) -> Event {
    Event::Finished {
        id,
        outcome: Outcome::Done { text: text.into() },
    }
}

fn word(id: u64, text: &str) -> Event {
    Event::Word {
        id,
        text: text.into(),
    }
}

#[test]
fn about_you_stream_is_cancelled_before_the_view_or_tab_can_take_it() {
    let settings = writepilot_core::suggest::Settings {
        instructions: "I write concise technical notes. Use simple words.".into(),
        length: writepilot_core::prompt::CompletionLength::Short,
        ..writepilot_core::suggest::Settings::default()
    };
    let mut t = T::with(settings, "We can discuss improvisation.");
    t.read();
    let id = t.last_id();
    assert_eq!(t.world().stables, ["I write concise technical notes. Use simple words.\n\n\u{1E}"]);
    for text in [" I", " I write", " I write concise"] {
        t.engine(word(id, text));
        assert_eq!(t.shown(), None);
        { let d = t.press(SCAN_TAB, NO_MODS); assert_not_taken(&mut t, d); }
    }
    assert!(t.world().cancels.contains(&id));
    t.engine(done(id, " I write concise"));
    assert_eq!(t.shown(), None);
    assert!(t.world().shows.is_empty());
    assert!(t.world().inserted.is_empty());
}

#[test]
fn clearing_a_forced_field_cancels_the_engine_and_late_output_stays_hidden() {
    let mut t = T::new("An unfinished thought");
    t.read();
    t.press(writepilot_core::keys::SCAN_ABOVE_TAB, CTRL);
    let id = t.last_id();
    t.engine(word(id, " continues"));
    assert_eq!(t.shown().as_deref(), Some(" continues"));
    let count = t.world().suggests.len();
    t.world().before = " \n\t".into();
    t.now += 40;
    t.read();
    assert!(t.world().cancels.contains(&id));
    t.engine(word(id, " continues tomorrow"));
    t.engine(done(id, " continues tomorrow"));
    assert_eq!(t.shown(), None);
    assert_eq!(t.world().suggests.len(), count);
    assert_eq!(t.press(SCAN_TAB, NO_MODS), Decision::Pass);
    assert!(t.world().inserted.is_empty());
}

#[test]
fn clearing_a_field_also_removes_the_previous_hint_already_waiting_to_fade() {
    let mut t = T::new("An unfinished thought");
    t.read();
    t.engine(done(t.last_id(), " continues"));
    t.world().before.push('x');
    t.now += 40;
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" continues"), "ordinary typing keeps the previous hint briefly");
    let pending = t.last_id();
    t.world().before.clear();
    t.now += 40;
    t.read();
    assert_eq!(t.shown(), None);
    assert!(t.world().at_once > 0, "empty fields skip even the view's fade-out");
    t.engine(done(pending, " another thought"));
    assert_eq!(t.shown(), None);
}

#[test]
fn a_diverged_fading_hint_is_not_redrawn_at_the_new_caret() {
    let mut t = T::new("An unfinished thought");
    t.read();
    t.engine(done(t.last_id(), " continues"));
    let shows = t.world().shows.len();
    t.now += 40;
    t.world().before.push('x');
    t.read();
    assert_eq!(t.world().shows.len(), shows,
        "a grace-period picture is obsolete: reading a moved caret must not show it anew");
    t.wait(super::FADE_MS);
    assert_eq!(t.shown(), None);
}

#[test]
fn mirror_pixels_clear_on_input_and_cannot_return_before_the_fresh_reading() {
    let mut t = T::full(Settings { positioning: Some(true), ..Settings::default() }, "An unfinished thought\n", Vec::new());
    t.world().app = "Telegram.exe".into();
    let mut reading = reading_of(&mut t.world(), t.now);
    reading.geometry.font = None;
    reading.geometry.caret.as_mut().unwrap().right = reading.geometry.caret.unwrap().left;
    t.o.on_reading(reading, t.now);
    let old = t.last_id();
    t.engine(word(old, " the text is written in a"));
    // Model the renderer's real fallback: an Inline request can draw a panel
    // when the empty current row has no calibrated baseline/font evidence.
    assert_eq!(t.o.shown.as_ref().unwrap().placement, Placement::Inline);
    assert!(t.o.shown.as_ref().unwrap().pixel_fit.unwrap().required);
    t.world().view.as_mut().unwrap().placement = Placement::Mirror;
    t.now += 20;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    assert_eq!(t.shown(), None, "the panel cannot cover a character while Qt settles its caret");
    let shows = t.world().shows.len();
    t.engine(word(old, " the text is written in a field"));
    assert_eq!(t.shown(), None, "an old model stream cannot resurrect the cleared panel");
    assert_eq!(t.world().shows.len(), shows);
    t.world().before.push_str("do");
    t.now += 40;
    t.read();
    assert_eq!(t.shown(), None, "the obsolete text must not move behind do during FADE_MS");
    assert_eq!(t.world().shows.len(), shows);
    let new = t.last_id();
    assert_ne!(old, new);
    t.engine(done(new, " not use placeholders"));
    assert_eq!(t.shown().as_deref(), Some(" not use placeholders"));
}

#[test]
fn panel_clear_request_precedes_native_edit_even_when_runtime_event_is_delayed() {
    use std::sync::atomic::Ordering;
    for panel in [false, true] {
        let mut t = T::new("An unfinished thought");
        t.read(); t.engine(word(t.last_id(), " continues"));
        let generation = t.world().presentations[0].as_ref().unwrap().generation;
        if panel { t.world().input_panel.publish(Some(generation)); }
        let checks = t.world().presentation_checks.clone().unwrap();
        let target = checks.target.as_ref().unwrap();
        let event = writepilot_hook::observe_passed_key(Some(&checks),
            KeyEvent { scan: SCAN_LETTER, down: true, mods: NO_MODS, own: false, numpad: None },
            Some((target.foreground, target.focus, target.pid)), t.now).unwrap();
        // The host may process this passed key immediately, while runtime has
        // not consumed KeyPassed. The request must already be queued for Panel.
        assert_eq!(t.world().panel_clear_requested.load(Ordering::Acquire), if panel { generation } else { 0 });
        assert!(t.shown().is_some(), "the hook requests, never waits or mutates view synchronously");
        assert!(checks.visibility().offered, "fast request alone does not revoke acceptance");
        if panel { t.world().view.as_mut().unwrap().placement = Placement::Mirror; }
        t.o.on_hook(event, t.now);
        if panel { assert_eq!(t.shown(), None, "ordinary runtime cleanup remains the fallback"); }
        else { assert!(t.shown().is_some(), "inline pixels survive"); }
    }
}

#[test]
fn native_inline_preview_does_not_become_an_unknown_overlay_panel() {
    let mut t = T::new("An unfinished thought");
    t.world().native_preview_available = true;
    t.read();
    t.engine(done(t.last_id(), " continues"));
    assert!(t.world().native_preview_calls > 0);
    let clears = t.world().at_once;
    t.now += 20;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    assert_eq!(t.world().at_once, clears, "the host's acknowledged preview is already inline");
}

#[test]
fn fresh_noop_reading_reveals_the_current_logical_stream_not_the_retained_picture() {
    let mut t = T::new("An unfinished thought");
    t.read(); let id = t.last_id(); t.engine(word(id, " continues"));
    t.now += 20;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    t.engine(word(id, " continues tomorrow"));
    assert_eq!(t.shown().as_deref(), Some(" continues"), "A stays while input awaits validation");
    assert_eq!(t.o.suggester.visible(), Some(" continues tomorrow"), "B may grow logically during the wait");
    // An accepted fresh reading confirms that this passed key made no edit.
    t.now += 20; t.read();
    assert_eq!(t.shown().as_deref(), Some(" continues tomorrow"), "redraw must use current undrawn B, not retained A");
}

#[test]
fn a_cleared_panel_waits_through_predating_and_early_qt_readings() {
    let mut t = T::new("An unfinished thought");
    t.read();
    let id = t.last_id();
    t.engine(word(id, " continues"));
    t.world().view.as_mut().unwrap().placement = Placement::Mirror;
    let mut older = reading_of(&mut t.world(), t.now);
    t.now += 20;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    // UIA finishes an already-running read after the hook observed this key.
    older.at_ms = t.now - 1;
    t.o.on_reading(older, t.now);
    assert_eq!(t.shown(), None, "a read taken before the key cannot reveal the panel");
    // Qt first reports the typed space after the old unmoved caret.
    t.world().after = " ".into();
    t.now += 10;
    t.read();
    assert_eq!(t.shown(), None, "the held early reading must preserve the presentation barrier");
    t.engine(word(id, " continues tomorrow"));
    assert_eq!(t.shown(), None);
    t.world().before.push(' ');
    t.world().after.clear();
    t.now += 10;
    t.read();
    assert_eq!(t.shown().as_deref(), Some("continues tomorrow"), "confirmed matching input can restore the current stream");
}

#[test]
fn key_between_matching_show_and_render_retires_both_possible_pending_outcomes() {
    for actual_panel in [false, true] {
    let mut t = T::new("An unfinished thought");
    t.world().placement_proof = Some(crate::view::HintPlacementProof::default());
    t.read();
    let id = t.last_id();
    t.engine(word(id, " continues"));
    let painted = t.world().painted_hint.unwrap();
    assert_eq!(painted.1, Placement::Inline);
    let clears = t.world().at_once;
    t.world().draw_pending = true;
    t.engine(word(id, " continues tomorrow"));
    let latest = t.world().presentations[0].as_ref().unwrap().clone();
    assert_ne!(latest.generation, painted.0);
    assert_eq!(latest.status(), crate::PresentationStatus::Pending);
    t.now += 20;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    assert_eq!(t.world().at_once, clears, "retiring B before its commit preserves proven inline A");
    assert_eq!(t.world().painted_hint, Some(painted));
    assert_eq!(latest.status(), crate::PresentationStatus::Revoked);
    let mut late_paints = Vec::new();
    let _ = latest.paint_hint(!actual_panel, || { late_paints.push(actual_panel); Ok::<(), ()>(()) });
    assert!(late_paints.is_empty(), "retirement blocks B after layout, including a late fallback to Panel");
    assert!(!t.world().presentation_checks.as_ref().unwrap().visibility().offered);
    t.world().draw_pending = false;
    t.now += 20;
    t.read();
    assert_ne!(t.world().presentations[0].as_ref().unwrap().generation, latest.generation,
        "a genuine fresh reading can enqueue a normal fallback-capable presentation again");
    }
}

#[test]
fn failed_partial_paint_cannot_reuse_older_inline_feedback() {
    let mut t = T::new("An unfinished thought");
    t.world().placement_proof = Some(crate::view::HintPlacementProof::default());
    t.read(); let id = t.last_id(); t.engine(word(id, " continues"));
    t.world().draw_pending = true; t.engine(word(id, " continues tomorrow"));
    let b = t.world().presentations[0].as_ref().unwrap().clone();
    assert!(b.paint_hint(true, || Err::<(), ()>(())).unwrap().is_err());
    b.fail();
    let clears = t.world().at_once;
    t.now += 20; assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    assert_eq!(t.world().at_once, clears + 1, "partial failed paint is unsafe even when shared feedback still says inline A");
}

#[test]
fn input_uses_actual_pending_paint_outcome_when_renderer_feedback_is_late() {
    for panel in [false, true] {
        let mut t = T::new("An unfinished thought");
        t.world().placement_proof = Some(crate::view::HintPlacementProof::default());
        t.read(); let id = t.last_id(); t.engine(word(id, " continues"));
        let painted_a = t.world().painted_hint;
        let clears = t.world().at_once;
        t.world().draw_pending = true;
        t.engine(word(id, " continues tomorrow"));
        let b = t.world().presentations[0].as_ref().unwrap().clone();
        assert!(b.paint_hint(!panel, || Ok::<(), ()>(())).unwrap().is_ok());
        assert_eq!(b.status(), crate::PresentationStatus::Pending);
        assert_eq!(t.world().painted_hint, painted_a, "shared Frame feedback still names A");
        t.now += 20; assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
        assert_eq!(t.world().at_once - clears, usize::from(panel), "only actual unsafe B commit clears the picture");
        assert_eq!(b.status(), crate::PresentationStatus::Revoked, "neither outcome authorizes stale acceptance");
    }
}

#[test]
fn a_panel_clear_of_the_field_only_shortens_while_matching_letters_are_typed() {
    for clear in [true, false] {
        let mut t = T::new("An unfinished thought");
        t.world().placement_proof = Some(crate::view::HintPlacementProof::default());
        t.world().panel_clear_of_field = clear;
        t.read();
        t.engine(done(t.last_id(), " continues today"));
        t.world().view.as_mut().unwrap().placement = Placement::Mirror;
        let generation = t.world().presentations[0].as_ref().unwrap().generation;
        t.world().painted_hint = Some((generation, Placement::Mirror));
        let clears = t.world().at_once;
        let asked = t.world().suggests.len();
        for (letter, rest) in [(' ', "continues today"), ('c', "ontinues today"), ('o', "ntinues today")] {
            t.now += 20;
            assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
            if clear {
                assert!(t.shown().is_some(), "a panel outside the field cannot cover the typed letter: it stays");
            } else {
                assert_eq!(t.shown(), None, "a panel that may cover the typed letter is cleared");
            }
            t.world().before.push(letter);
            t.now += 20;
            t.read();
            assert_eq!(t.shown().as_deref(), Some(rest));
            let generation = t.world().presentations[0].as_ref().unwrap().generation;
            t.world().painted_hint = Some((generation, Placement::Mirror));
        }
        assert_eq!(t.world().at_once - clears, if clear { 0 } else { 3 });
        assert_eq!(t.world().suggests.len(), asked, "matching letters ask the model nothing new");
    }
}

#[test]
fn fresh_matching_text_can_restore_a_panel_while_proven_inline_stays_continuous() {
    for panel in [true, false] {
        let mut t = T::new("An unfinished thought");
        t.read();
        t.engine(done(t.last_id(), " continues"));
        if panel { t.world().view.as_mut().unwrap().placement = Placement::Mirror; }
        let clears = t.world().at_once;
        t.now += 20;
        assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
        assert_eq!(t.shown().is_none(), panel, "only a panel loses its visual placement proof on input");
        t.world().before.push(' ');
        t.now += 40;
        t.read();
        assert_eq!(t.shown().as_deref(), Some("continues"));
        assert_eq!(t.world().at_once - clears, usize::from(panel),
            "the existing inline matching-prefix path must not acquire a hide/show cycle");
    }
}

#[test]
fn focus_change_without_a_new_reading_revokes_the_old_hint_and_late_engine_output() {
    let mut t = T::new("An unfinished thought");
    t.read();
    let id = t.last_id();
    t.engine(word(id, " continues"));
    let old = t.world().presentations[0].clone().unwrap();
    assert_eq!(t.shown().as_deref(), Some(" continues"));
    let stale_reading = reading_of(&mut t.world(), t.now);
    let barrier = stale_reading.seq + 1;

    // Windows has reported a different focus. The new provider never returns a
    // Reading; there is no key press or empty-field snapshot to clean up for us.
    t.now += 1;
    t.o.on_focus_changed(barrier, t.now);
    assert_eq!(t.shown(), None, "a missing UIA reading must not retain the old surface");
    assert!(t.world().at_once > 0);
    assert_eq!(old.status(), crate::PresentationStatus::Revoked);
    assert!(t.world().cancels.contains(&id));
    assert!(t.o.reading.is_none());

    t.o.on_reading(stale_reading, t.now);
    t.engine(word(id, " continues tomorrow"));
    t.engine(done(id, " continues tomorrow"));
    t.wait(500);
    assert_eq!(t.shown(), None);
    assert_eq!(t.press(SCAN_TAB, NO_MODS), Decision::Pass);
    assert!(t.world().inserted.is_empty());
}

#[test]
fn focus_change_clears_a_fading_hint_and_new_reading_can_resume() {
    let mut t = T::new("An unfinished thought");
    t.read();
    t.engine(done(t.last_id(), " continues"));
    t.world().before.push('x');
    t.now += 40;
    t.read();
    assert!(t.shown().is_some());
    let barrier = t.world().seq + 1;
    t.o.on_focus_changed(barrier, t.now);
    assert_eq!(t.shown(), None);
    assert!(t.world().at_once > 0);
    t.world().seq = barrier;
    t.world().before = "Another unfinished thought".into();
    t.now += 1;
    t.read();
    let new = t.last_id();
    t.engine(word(new, " continues"));
    assert_eq!(t.shown().as_deref(), Some(" continues"));
    t.o.on_focus_changed(barrier, t.now);
    assert!(t.shown().is_some(), "a delayed old focus barrier cannot erase newer state");
}

#[test]
fn focus_change_clears_a_real_typo_fix_before_its_logical_hide() {
    let mut t = T::new("I will see you tomorow");
    t.read();
    t.o.set_speller(Arc::new(writepilot_core::typo::Speller::builtin()));
    t.type_text(" ");
    assert!(t.world().fix.as_ref().is_some_and(|(_, fix)| fix.contains("tomorrow")));
    assert!(t.world().view.is_none());
    let clears = t.world().at_once;
    let barrier = t.world().seq + 1;
    t.o.on_focus_changed(barrier, t.now);
    assert_eq!(t.world().at_once, clears + 1,
        "HideFix must not relinquish the pane before its no-fade clear is queued");
    assert!(t.world().fix.is_none());
    assert!(t.world().gate.snapshot().swap.is_none());
}

#[test]
fn focus_change_force_clears_a_hint_already_released_to_the_normal_fade() {
    let mut t = T::new("An unfinished thought");
    t.read();
    t.engine(word(t.last_id(), " continues"));
    t.press(SCAN_ESC, NO_MODS);
    assert!(t.shown().is_none(), "the logical view marker is already released");
    let clears = t.world().at_once;
    let barrier = t.world().seq + 1;
    t.o.on_focus_changed(barrier, t.now);
    assert_eq!(t.world().at_once, clears + 1,
        "focus loss must queue a physical no-fade clear even after a normal hide");
}

// Removing the focus cache would request a different hint on an unchanged return.
#[test]
fn ocr_context_keeps_host_drafts_out_of_captures_when_pixel_positioning_is_off() {
    let settings = Settings { sources: crate::ContextSettings { screen: true, clipboard: false },
        positioning: Some(false), ..Default::default() };
    let mut t = T::full(settings, "An unfinished thought", Vec::new());
    t.world().native_preview_available = true;
    t.read();
    assert_eq!(t.world().captures.len(),1);
    t.engine(word(t.last_id(), " continues tomorrow"));
    assert_eq!(t.world().native_preview_calls,0, "an available host draft must not be attempted while OCR can capture it");
    assert_eq!(t.world().before,"An unfinished thought");
    assert!(t.world().view.is_some());
    assert!(t.world().view.as_ref().unwrap().pixel_fit.is_none());
}

#[test]
fn positioning_and_screen_context_have_independent_capture_and_render_controls() {
    for (screen, positioning) in [(false, true), (true, false)] {
        let settings = Settings { sources: crate::ContextSettings { screen, clipboard: false }, positioning: Some(positioning), ..Default::default() };
        let mut t = T::full(settings.clone(), "An unfinished thought", Vec::new());
        t.read();
        assert_eq!(t.world().captures.len(), usize::from(screen));
        t.engine(word(t.last_id(), " continues tomorrow"));
        assert_eq!(t.world().view.as_ref().unwrap().pixel_fit.is_some(), positioning);
        let count = t.world().suggests.len();
        t.o.apply(Settings { positioning: Some(!positioning), ..settings }, t.now);
        t.render_if_ready();
        assert_eq!(t.world().view.as_ref().unwrap().pixel_fit.is_some(), !positioning);
        assert_eq!(t.world().suggests.len(), count, "positioning alone must not regenerate the hint");
    }
}

#[test]
fn window_memory_returns_same_hint_with_fresh_geometry_and_fresh_tab_receipt() {
    let mut t = T::new("An unfinished thought");
    t.world().source_lease = writepilot_field::SourceLease::new(|| true);
    t.read();
    let id = t.last_id();
    t.engine(word(id, " continues tomorrow"));
    let old = t.world().presentations[0].clone().unwrap();
    let count = t.world().suggests.len();
    let barrier = t.world().seq + 1;
    t.o.on_focus_changed(barrier, t.now);
    t.world().seq = barrier;
    assert_eq!(old.status(), crate::PresentationStatus::Revoked);
    assert_eq!(t.press(SCAN_TAB, NO_MODS), Decision::Pass);
    t.world().draw_pending = true;
    t.world().moved = (70, 35);
    t.now += 10;
    t.read();
    assert_eq!(t.world().suggests.len(), count, "return must not ask the engine");
    assert_eq!(t.world().view.as_ref().unwrap().text, " continues tomorrow");
    assert_eq!(t.world().view.as_ref().unwrap().caret.unwrap().y, 235);
    assert_eq!(t.press(SCAN_TAB, NO_MODS), Decision::Pass, "no old Tab permission");
    t.world().draw_pending = false;
    t.render_if_ready();
    let new = t.world().presentations[0].clone().unwrap();
    assert_ne!(old.generation, new.generation);
    assert!(t.world().gate.input_is_stale(), "Tab passed before the fresh source read");
    t.now += 1;
    t.read(); // advance the fake clock: a reading after the physical Tab
    t.engine(done(id, " a late different continuation"));
    assert_eq!(t.world().view.as_ref().unwrap().text, " continues tomorrow");
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(_)));
    assert_eq!(t.world().before, "An unfinished thought continues");
}

#[test]
fn alt_tab_parks_the_visible_hint_without_republishing_its_old_key_snapshot() {
    for shift in [false, true] {
        let mut t = T::new("An unfinished thought");
        t.world().source_lease = writepilot_field::SourceLease::new(|| true);
        t.read();
        t.engine(word(t.last_id(), " continues tomorrow"));
        let original = t.world().presentations[0].clone().unwrap();
        let requests = t.world().suggests.len();
        let published = t.world().published;
        assert_eq!(t.press(0x38, NO_MODS), Decision::Pass);
        if shift { assert_eq!(t.press(0x2a, Mods { alt: true, ..NO_MODS }), Decision::Pass); }
        assert_eq!(t.press(SCAN_TAB, Mods { alt: true, shift, ..NO_MODS }), Decision::Pass);
        t.wait(1);
        assert_eq!(t.world().published, published, "focus navigation must keep the old key snapshot invalidated");
        let barrier = t.world().seq + 1;
        t.o.on_focus_changed(barrier, t.now);
        t.world().seq = barrier;
        assert!(t.events().iter().any(|event| matches!(event, RuntimeEvent::SuggestionMemory { restored: false, .. })),
            "Alt+Tab must preserve an acknowledged hint when no possible edit is unread");
        assert_eq!(original.status(), crate::PresentationStatus::Revoked);
        t.world().draw_pending = true;
        t.now += 1;
        t.read();
        assert_eq!(t.world().suggests.len(), requests, "returning to the unchanged source does not regenerate its hint");
        assert_eq!(t.shown().as_deref(), Some(" continues tomorrow"));
        assert!(!t.world().presentation_checks.as_ref().unwrap().visibility().offered,
            "the remembered text still needs its own fresh render acknowledgement");
        t.world().draw_pending = false;
        t.render_if_ready();
        assert_ne!(original.generation, t.world().presentations[0].as_ref().unwrap().generation);
        assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptWord { .. }))));
    }
}

#[test]
fn trace_links_a_request_to_its_frame_and_excludes_the_previous_tabs_late_reply() {
    use crate::HintTrace;
    let mut t = T::new("First unfinished thought");
    t.read();
    let old_id = t.last_id();
    t.world().element += 1;
    t.world().before = "Second unfinished thought".into();
    t.read();
    let new_id = t.last_id();
    assert_ne!(old_id, new_id);
    t.engine(word(old_id, " stale"));
    t.engine(word(new_id, " fresh"));
    let w = t.world();
    let requests: Vec<_> = w.hint_trace.iter().filter(|row| matches!(row.2, HintTrace::Request)).collect();
    assert_eq!(requests.len(), 2);
    assert_ne!(requests[0].1, requests[1].1);
    assert_ne!(requests[0].3, requests[1].3);
    let submits: Vec<_> = w.hint_trace.iter().filter(|row| matches!(row.2, HintTrace::Submitted { .. })).collect();
    assert_eq!(submits.len(), 1);
    let submitted = submits[0];
    assert_eq!((submitted.0, submitted.1, submitted.3), (requests[1].0, requests[1].1, requests[1].3));
    assert!(matches!(submitted.2, HintTrace::Submitted { generation: Some(g) }
        if g == w.presentations[0].as_ref().unwrap().generation));
}

#[test]
fn alt_tab_never_parks_a_hint_after_an_unread_possible_edit() {
    for (scan, mods) in [
        (SCAN_LETTER, NO_MODS), (SCAN_LETTER, CTRL),
        (0x1c, NO_MODS), (SCAN_TAB, Mods { shift: true, ..NO_MODS }),
    ] {
        let mut t = T::new("An unfinished thought");
        t.world().source_lease = writepilot_field::SourceLease::new(|| true);
        t.read();
        t.engine(word(t.last_id(), " continues tomorrow"));
        assert_eq!(t.press(scan, mods), Decision::Pass);
        assert_eq!(t.press(0x38, NO_MODS), Decision::Pass);
        assert_eq!(t.press(SCAN_TAB, Mods { alt: true, ..NO_MODS }), Decision::Pass);
        let barrier = t.world().seq + 1;
        t.o.on_focus_changed(barrier, t.now);
        t.world().seq = barrier;
        assert!(!t.events().iter().any(|event| matches!(event, RuntimeEvent::SuggestionMemory { restored: false, .. })),
            "navigation cannot erase an unread possible edit: scan {scan:#x}, mods {mods:?}");
        let count = t.world().suggests.len();
        t.now += 1;
        t.read();
        assert_eq!(t.shown(), None);
        assert_eq!(t.world().suggests.len(), count + 1);
    }
}

#[test]
fn alt_tab_memory_still_rejects_changed_source_or_destroyed_source_lifetime() {
    use std::sync::atomic::{AtomicBool, Ordering};
    for destroyed in [false, true] {
        let live = Arc::new(AtomicBool::new(true));
        let proof = live.clone();
        let mut t = T::new("An unfinished thought");
        t.world().source_lease = writepilot_field::SourceLease::new(move || proof.load(Ordering::Acquire));
        t.read();
        t.engine(word(t.last_id(), " continues tomorrow"));
        t.press(0x38, NO_MODS);
        t.press(SCAN_TAB, Mods { alt: true, ..NO_MODS });
        let barrier = t.world().seq + 1;
        t.o.on_focus_changed(barrier, t.now);
        t.world().seq = barrier;
        assert!(t.events().iter().any(|event| matches!(event, RuntimeEvent::SuggestionMemory { restored: false, .. })));
        if destroyed { live.store(false, Ordering::Release); }
        else { t.world().before.push('x'); }
        let count = t.world().suggests.len();
        t.now += 1;
        t.read();
        assert_eq!(t.shown(), None);
        assert_eq!(t.world().suggests.len(), count + 1);
        assert!(!t.events().iter().any(|event| matches!(event, RuntimeEvent::SuggestionMemory { restored: true, .. })));
    }
}

#[test]
fn only_a_reading_after_possible_input_can_restore_navigation_only_parking() {
    for fresh in [false, true] {
        let mut t = T::new("An unfinished thought");
        t.world().source_lease = writepilot_field::SourceLease::new(|| true);
        t.read();
        t.engine(word(t.last_id(), " continues tomorrow"));
        t.now += 10;
        // A harmless-looking key remains a possible edit until the field confirms it.
        t.press(SCAN_LETTER, CTRL);
        let reading_at = if fresh { t.now } else { t.now - 1 };
        let reading = reading_of(&mut t.world(), reading_at);
        t.o.on_reading(reading, t.now);
        t.render_if_ready();
        t.now += 10;
        t.press(0x38, NO_MODS);
        t.press(SCAN_TAB, Mods { alt: true, ..NO_MODS });
        let barrier = t.world().seq + 1;
        t.o.on_focus_changed(barrier, t.now);
        assert_eq!(t.events().iter().any(|event| matches!(event, RuntimeEvent::SuggestionMemory { restored: false, .. })), fresh);
    }
}

#[test]
fn a_reading_held_before_the_caret_move_does_not_clear_the_possible_edit_barrier() {
    let mut t = T::new("An unfinished thought");
    t.world().source_lease = writepilot_field::SourceLease::new(|| true);
    t.read();
    t.engine(word(t.last_id(), " continues tomorrow"));
    t.now += 10;
    t.press(SCAN_LETTER, NO_MODS);
    // A provider reports the new text after the old caret before moving it.
    t.world().after.push('x');
    t.read();
    assert!(t.events().contains(&RuntimeEvent::ReadingHeld));
    t.press(0x38, NO_MODS);
    t.press(SCAN_TAB, Mods { alt: true, ..NO_MODS });
    let barrier = t.world().seq + 1;
    t.o.on_focus_changed(barrier, t.now);
    assert!(!t.events().iter().any(|event| matches!(event, RuntimeEvent::SuggestionMemory { restored: false, .. })),
        "a reading explicitly held as incomplete cannot confirm the pre-navigation edit");
}

#[test]
fn window_memory_never_reuses_a_different_window_field_or_changed_source() {
    for change in 0..5 {
        let mut t = T::new("An unfinished thought");
        t.world().source_lease = writepilot_field::SourceLease::new(|| true);
        t.read();
        t.engine(word(t.last_id(), " continues tomorrow"));
        let count = t.world().suggests.len();
        let barrier = t.world().seq + 1;
        t.o.on_focus_changed(barrier, t.now);
        t.world().seq = barrier;
        match change {
            0 => t.world().focus += 1,
            1 => t.world().element += 1,
            2 => t.world().before.push('x'),
            3 => t.world().source_lease = writepilot_field::SourceLease::new(|| true),
            _ => t.world().source_lease = None,
        }
        t.read();
        assert_eq!(t.shown(), None, "case {change}");
        assert_eq!(t.world().suggests.len(), count + 1, "case {change}");
    }
}

#[test]
fn window_memory_switches_between_two_sources_without_crossing_hints() {
    let mut t = T::new("An unfinished thought");
    let a = writepilot_field::SourceLease::new(|| true).unwrap();
    let b = writepilot_field::SourceLease::new(|| true).unwrap();
    t.world().source_lease = Some(a.clone());
    t.read();
    t.engine(word(t.last_id(), " continues tomorrow"));
    // No separate focus notification: a new target reading must also park/revoke.
    t.world().focus = 20;
    t.world().source_lease = Some(b);
    t.read();
    assert_eq!(t.shown(), None);
    t.engine(word(t.last_id(), " starts today"));
    let count = t.world().suggests.len();
    t.world().focus = 10;
    t.world().source_lease = Some(a);
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" continues tomorrow"));
    assert_eq!(t.world().suggests.len(), count);
}

#[test]
fn window_memory_discards_revoked_sources_settings_and_deleted_data() {
    for change in 0..3 {
        use std::sync::atomic::{AtomicBool, Ordering};
        let live = Arc::new(AtomicBool::new(true));
        let proof = live.clone();
        let mut t = T::new("An unfinished thought");
        t.world().source_lease = writepilot_field::SourceLease::new(move || proof.load(Ordering::Acquire));
        t.read();
        t.engine(word(t.last_id(), " continues tomorrow"));
        let barrier = t.world().seq + 1;
        t.o.on_focus_changed(barrier, t.now);
        t.world().seq = barrier;
        match change {
            0 => live.store(false, Ordering::Release),
            1 => t.o.apply(Settings::default().into(), t.now),
            _ => { t.o.delete_saved(crate::Deletion::All, t.now).unwrap(); },
        }
        let count = t.world().suggests.len();
        t.read();
        assert_eq!(t.shown(), None, "case {change}");
        assert_eq!(t.world().suggests.len(), count + 1, "case {change}");
    }
}

#[test]
fn window_memory_never_parks_unacknowledged_or_pending_acceptance() {
    for pending_accept in [false, true] {
        let mut t = T::new("An unfinished thought");
        t.world().source_lease = writepilot_field::SourceLease::new(|| true);
        t.read();
        t.world().draw_pending = !pending_accept;
        t.engine(word(t.last_id(), " continues tomorrow"));
        if pending_accept {
            t.world().acceptance_pending = true;
            assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(_)));
        }
        let barrier = t.world().seq + 1;
        t.o.on_focus_changed(barrier, t.now);
        t.world().seq = barrier;
        t.world().draw_pending = false;
        let count = t.world().suggests.len();
        t.read();
        assert_eq!(t.shown(), None);
        assert_eq!(t.world().suggests.len(), count + 1);
        assert!(t.world().inserted.is_empty());
    }
}

// A seventeenth parked source must evict the oldest, without replacing another window's text.
#[test]
fn window_memory_rejects_incomplete_context_at_parking_and_return() {
    for at_return in [false, true] {
        let mut t = T::new("An unfinished thought");
        t.world().source_lease = writepilot_field::SourceLease::new(|| true);
        t.world().context_incomplete = !at_return;
        t.read();
        t.engine(word(t.last_id(), " continues tomorrow"));
        let barrier = t.world().seq + 1;
        t.o.on_focus_changed(barrier, t.now);
        t.world().seq = barrier;
        t.world().context_incomplete = at_return;
        let count = t.world().suggests.len();
        t.read();
        assert_eq!(t.world().suggests.len(), count + 1);
        assert_eq!(t.shown(), None);
    }
}

#[test]
fn window_memory_refuses_an_entry_larger_than_its_ram_budget() {
    let mut t = T::new("An unfinished thought");
    t.world().source_lease = writepilot_field::SourceLease::new(|| true);
    let mut reading = reading_of(&mut t.world(), t.now);
    reading.field.element_name = "x".repeat(2 * 1024 * 1024);
    t.o.on_reading(reading, t.now);
    t.engine(word(t.last_id(), " continues tomorrow"));
    let barrier = t.world().seq + 1;
    t.o.on_focus_changed(barrier, t.now);
    assert!(!t.events().iter().any(|event| matches!(event, RuntimeEvent::SuggestionMemory { restored: false, .. })));
}

// Losing a lifetime observation is not a user leaving the field; it must not reset delete/visit privacy state.
#[test]
fn window_memory_lease_flap_does_not_record_a_visit_or_resurrect_deleted_writing() {
    for deleted in [false, true] {
        let mut settings = Settings::default();
        settings.suggest.record = true;
        settings.suggest.record_unaccepted = true;
        let mut t = T::full(settings, "I am writing a long letter to my friend about the trip", Vec::new());
        let lease = writepilot_field::SourceLease::new(|| true).unwrap();
        t.world().source_lease = Some(lease.clone());
        t.read();
        if deleted { t.o.delete_saved(crate::Deletion::All, t.now).unwrap(); }
        t.world().source_lease = None;
        t.read();
        t.world().source_lease = Some(lease);
        t.read();
        assert_eq!(t.world().store.samples.len(), 0, "lease change is not focus loss, deleted={deleted}");
        t.world().element += 1;
        t.world().before.clear();
        t.read();
        assert_eq!(t.world().store.samples.len(), usize::from(!deleted), "a real visit ends once");
    }
}

#[test]
fn window_memory_evicts_the_least_recent_source() {
    let mut t = T::new("An unfinished thought");
    let first = writepilot_field::SourceLease::new(|| true).unwrap();
    t.world().source_lease = Some(first.clone());
    for index in 0..17 {
        t.world().focus = 10 + index;
        if index > 0 { t.world().source_lease = writepilot_field::SourceLease::new(|| true); }
        t.read();
        t.engine(word(t.last_id(), " continues tomorrow"));
    }
    let barrier = t.world().seq + 1;
    t.o.on_focus_changed(barrier, t.now);
    t.world().seq = barrier;
    t.world().focus = 10;
    t.world().source_lease = Some(first);
    let count = t.world().suggests.len();
    t.read();
    assert_eq!(t.world().suggests.len(), count + 1);
    assert_eq!(t.shown(), None);
}

fn pending_line_break_rewrite() -> T {
    let mut t = T::new("He go to the office yesterday.");
    t.world().access = RewriteAccess { selection: true, restore_selection: true, replace: true, elevated: false };
    t.read();
    assert!(t.world().gate.snapshot().rewrite_field);
    t.press(writepilot_core::keys::SCAN_ENTER, Mods { shift: true, ..NO_MODS });
    t.world().before.push('\n');
    t.press(SCAN_LETTER, NO_MODS);
    t.world().before.push('a');
    t.world().selected = "a".into();
    let key = Chord::new(SCAN_D, CTRL);
    assert_eq!(t.press(SCAN_D, CTRL), Decision::Swallow(Some(Command::RecheckRewrite { key })));
    assert!(t.o.rewrite.is_none(), "a stale capability cannot open Rewrite");
    assert!(t.world().accept_lease.is_some(), "following keys stay ordered behind the shortcut");
    t
}

#[test]
fn a_delayed_line_break_shortcut_cannot_adopt_a_new_source() {
    let mut t = T::new("first source");
    t.world().access = RewriteAccess { selection: true, restore_selection: true, replace: true, elevated: false };
    t.read();
    let lease = t.new_accept_lease();
    let source = Some(writepilot_hook::Target { foreground: 1, focus: 10, pid: 7, element_id: vec![1] });
    // A hook command from A waits in its relay while a reading from B arrives first.
    t.world().element += 1;
    t.world().before = "second source".into();
    t.world().selected = "second source".into();
    t.now += 1;
    t.read();
    t.o.on_hook(HookEvent::RewriteCheck { source, lease }, t.now);
    t.now += 1;
    t.read();
    assert!(t.o.rewrite.is_none(), "the shortcut from A must never capture B");
    assert!(!t.world().to_app.contains(&SCAN_D), "the shortcut from A must never be replayed in B");
}

#[test]
fn a_recheck_that_finds_nothing_to_rewrite_returns_the_key_and_says_why() {
    let mut t = pending_line_break_rewrite();
    t.events();
    // the fresh reading: the caret on an empty line, nothing selected
    t.world().before = "first line\n".into();
    t.world().after = String::new();
    t.world().selected = String::new();
    t.now += 20;
    t.read();
    assert!(t.o.rewrite.is_none());
    let events = t.events();
    assert!(events.contains(&RuntimeEvent::RewriteKeyPassed(RewritePass::NothingToRewrite, None, None)), "{events:?}");
}

#[test]
fn a_recheck_for_another_source_returns_the_key_and_says_why() {
    let mut t = T::new("first source");
    t.world().access = RewriteAccess { selection: true, restore_selection: true, replace: true, elevated: false };
    t.read();
    let lease = t.new_accept_lease();
    let source = Some(writepilot_hook::Target { foreground: 1, focus: 10, pid: 7, element_id: vec![1] });
    t.world().element += 1;
    t.now += 1;
    t.read();
    t.events();
    t.o.on_hook(HookEvent::RewriteCheck { source, lease }, t.now);
    let events = t.events();
    assert!(events.contains(&RuntimeEvent::RewriteKeyPassed(RewritePass::RecheckUnavailable, None, None)), "{events:?}");
}

#[test]
fn a_rewrite_key_passed_by_the_hook_reaches_the_application_log() {
    let mut t = T::new("Thanks for the quick");
    t.events();
    t.o.on_hook(HookEvent::RewriteKeyPassed(RewritePass::SelectionNotRestorable), t.now);
    assert_eq!(t.events(), vec![RuntimeEvent::RewriteKeyPassed(RewritePass::SelectionNotRestorable, None, None)]);
}

#[test]
fn an_unreadable_pass_names_the_reader_code_of_the_reading_it_rests_on() {
    use writepilot_field::UnreadableReason;
    let mut t = T::new("Thanks for the quick");
    t.world().unreadable = true;
    t.now += 20;
    t.read();
    t.events();
    // the synthetic reading records no reader code: the pass says so rather than naming a stale one
    t.o.field_unreadable = Some(UnreadableReason::TextPatternUnavailable);
    t.world().unreadable = true;
    t.now += 20;
    t.read();
    t.events();
    t.o.on_hook(HookEvent::RewriteKeyPassed(RewritePass::Unreadable), t.now);
    assert_eq!(t.events(), vec![RuntimeEvent::RewriteKeyPassed(RewritePass::Unreadable, None, None)]);
    // the code of the latest unreadable reading travels with the pass; a readable reading after it does not clear it
    // (the hook may have decided on the snapshot published before that reading)
    t.o.field_unreadable = Some(UnreadableReason::TextCaretUnknown);
    t.world().unreadable = false;
    t.now += 20;
    t.read();
    t.events();
    t.o.on_hook(HookEvent::RewriteKeyPassed(RewritePass::Unreadable), t.now);
    assert_eq!(t.events(),
        vec![RuntimeEvent::RewriteKeyPassed(RewritePass::Unreadable, Some(UnreadableReason::TextCaretUnknown), None)]);
    // any other reason carries no reader code
    t.o.on_hook(HookEvent::RewriteKeyPassed(RewritePass::Composing), t.now);
    assert_eq!(t.events(), vec![RuntimeEvent::RewriteKeyPassed(RewritePass::Composing, None, None)]);
}

#[test]
fn a_no_text_field_pass_names_what_the_reader_saw_of_the_element() {
    use writepilot_field::{NoTextFieldDetails, UnreadableReason};
    let element = NoTextFieldDetails {
        control_type: Some(50_033), has_text_pattern: false, has_value_pattern: false, matches_current_focus: Some(false),
    };
    let mut t = T::new("Thanks for the quick");
    t.read();
    t.events();
    t.o.field_unreadable = Some(UnreadableReason::NoTextField);
    t.o.field_unreadable_element = Some(element);
    t.o.on_hook(HookEvent::RewriteKeyPassed(RewritePass::Unreadable), t.now);
    assert_eq!(t.events(),
        vec![RuntimeEvent::RewriteKeyPassed(RewritePass::Unreadable, Some(UnreadableReason::NoTextField), Some(element))]);
    // another reader code, or another reason, carries no element
    t.o.field_unreadable = Some(UnreadableReason::TextCaretUnknown);
    t.o.on_hook(HookEvent::RewriteKeyPassed(RewritePass::Unreadable), t.now);
    assert_eq!(t.events(),
        vec![RuntimeEvent::RewriteKeyPassed(RewritePass::Unreadable, Some(UnreadableReason::TextCaretUnknown), None)]);
    t.o.field_unreadable = Some(UnreadableReason::NoTextField);
    t.o.on_hook(HookEvent::RewriteKeyPassed(RewritePass::NothingToRewrite), t.now);
    assert_eq!(t.events(), vec![RuntimeEvent::RewriteKeyPassed(RewritePass::NothingToRewrite, None, None)]);
}

#[test]
fn line_break_rewrite_waits_for_fresh_source_then_opens_exactly_once() {
    let mut t = pending_line_break_rewrite();
    t.now += 20;
    t.read();
    assert!(t.o.rewrite_check.is_none());
    assert!(t.world().accept_lease.is_none());
    let started = t.events().into_iter().filter(|e| matches!(e, RuntimeEvent::RewriteStarted { .. })).count();
    assert_eq!(started, 1);
    assert!(t.o.rewrite.is_some());
    assert!(!t.world().to_app.contains(&SCAN_D));
    t.read();
    t.wait(400);
    assert!(!t.events().iter().any(|e| matches!(e, RuntimeEvent::RewriteStarted { .. })));
}

#[test]
fn a_capture_that_outlives_its_keyboard_lease_cannot_open_rewrite() {
    let mut t = pending_line_break_rewrite();
    t.world().expire_lease_on_capture = true;
    t.now += 20;
    t.read();
    assert!(t.o.rewrite.is_none());
    assert!(!t.events().iter().any(|e| matches!(e, RuntimeEvent::RewriteStarted { .. })));
    assert!(!t.world().to_app.contains(&SCAN_D));
}

#[test]
fn a_lost_keyboard_lease_cannot_open_deferred_rewrite() {
    let mut t = pending_line_break_rewrite();
    t.world().accept_lease = None;
    t.now += 20;
    t.read();
    assert!(t.o.rewrite.is_none());
    assert!(t.o.rewrite_check.is_none());
}

#[test]
fn line_break_rewrite_returns_once_after_a_fresh_refusal_in_the_same_field() {
    let mut t = pending_line_break_rewrite();
    t.now += 10;
    t.world().access.replace = false;
    t.read();
    assert!(t.o.rewrite.is_none());
    assert!(t.o.rewrite_check.is_none());
    assert!(t.world().accept_lease.is_none());
    assert_eq!(t.world().to_app.iter().filter(|&&scan| scan == SCAN_D).count(), 1);
    t.wait(400);
    assert_eq!(t.world().to_app.iter().filter(|&&scan| scan == SCAN_D).count(), 1);
}

#[test]
fn line_break_rewrite_never_returns_without_a_fresh_source() {
    for cutoff in 0..3 {
        let mut t = pending_line_break_rewrite();
        t.now += 10;
        // The app changes its virtual editor without moving the native HWND or
        // sending a mouse event. No trustworthy reading has arrived yet.
        t.world().element += 1;
        match cutoff {
            0 => t.wait(300),
            1 => t.o.stop(),
            _ => t.o.apply(Settings::default(), t.now),
        }
        assert!(t.o.rewrite.is_none());
        assert!(t.o.rewrite_check.is_none());
        assert!(t.world().accept_lease.is_none());
        assert!(!t.world().to_app.contains(&SCAN_D), "stale return, cutoff={cutoff}");
        t.wait(400);
        assert!(!t.world().to_app.contains(&SCAN_D));
    }
}

#[test]
fn line_break_rewrite_does_not_send_the_shortcut_to_a_different_editor_in_the_same_window() {
    let mut t = pending_line_break_rewrite();
    t.now += 10;
    t.world().element += 1;
    t.world().access.replace = false;
    t.read();
    assert!(t.o.rewrite.is_none());
    assert!(t.o.rewrite_check.is_none());
    assert!(t.world().accept_lease.is_none());
    t.wait(400);
    assert!(!t.world().to_app.contains(&SCAN_D));

    assert_eq!(t.press(SCAN_D, CTRL), Decision::Pass);
    assert_eq!(t.world().to_app.iter().filter(|&&scan| scan == SCAN_D).count(), 1);
}

#[test]
fn focus_change_preserves_an_open_rewrite_but_not_its_old_source_keys() {
    let mut t = T::new("Note: ");
    t.read();
    start_rewrite(&mut t, "fix me please now");
    let barrier = t.world().seq + 1;
    t.o.on_focus_changed(barrier, t.now);
    assert!(t.o.rewrite.is_some());
    assert!(!t.world().gate.snapshot().rewrite_open);
    assert!(!t.events().iter().any(|e| matches!(e, RuntimeEvent::RewriteCancelled)));
    t.world().seq = barrier;
    t.now += 1;
    t.read();
    assert!(t.world().gate.snapshot().rewrite_open, "freshly reading the captured source restores its window keys");
}

#[test]
fn focus_change_revokes_fix_list_and_icon_without_another_field_snapshot() {
    use writepilot_core::suggest::{Anchor, List, ListItem};
    let mut t = T::new("An unfinished thought");
    t.read();
    t.o.draw_fix("alot".into(), "a lot".into());
    t.o.draw_list(List {
        kind: ListKind::Strip,
        items: vec![ListItem { text: "later".into(), label: "1".into(), mark: false, emoji: false }],
        numbered: true, selected: Some(0), anchor: Anchor::Caret, ticket: 1,
    });
    t.render_if_ready();
    let fix = t.world().presentations[1].clone().unwrap();
    let list = t.world().presentations[2].clone().unwrap();
    assert!(t.world().fix.is_some() && t.world().list.is_some() && t.world().icon.is_some());
    let barrier = t.world().seq + 1;
    t.o.on_focus_changed(barrier, t.now);
    assert_eq!(fix.status(), crate::PresentationStatus::Revoked);
    assert_eq!(list.status(), crate::PresentationStatus::Revoked);
    assert!(t.world().fix.is_none() && t.world().list.is_none() && t.world().icon.is_none());
    assert!(t.o.fix.is_none() && t.o.list.is_none());
    assert_eq!(t.press(SCAN_TAB, NO_MODS), Decision::Pass);
}

#[test]
fn focus_change_during_acceptance_drops_late_results_without_insertion_or_replay() {
    let mut t = waiting_acceptance();
    let id = t.last_id();
    let request = t.world().accept_jobs.front().unwrap().clone();
    let barrier = t.world().seq + 1;
    t.o.on_focus_changed(barrier, t.now);
    assert!(request.cancellation.cancelled());
    assert!(t.world().cancels.contains(&id));
    t.engine(word(id, " continues tomorrow and later"));
    t.engine(done(id, " continues tomorrow and later"));
    t.o.pump_accept(t.now);
    t.wait(500);
    assert_eq!(t.shown(), None);
    assert!(t.world().inserted.is_empty());
    assert!(t.world().to_app.is_empty(), "the swallowed Tab is never replayed into a different focus");
    assert!(t.world().gate.snapshot().offered.is_none());
}

#[test]
fn typing_reading_request_reply_tab_insert_reread_and_shortening() {
    let mut t = T::new("Thanks for the quick");
    t.read();
    assert_eq!(
        t.world().suggests,
        vec![(101, "Thanks for the quick".to_string())]
    );
    t.now += 12;
    t.engine(word(101, " reply"));
    assert_eq!(t.shown().as_deref(), Some(" reply"));
    t.engine(done(101, " reply, see you"));
    let frame = t.world().view.clone().unwrap();
    assert_eq!(frame.text, " reply, see you");
    assert_eq!(frame.placement, Placement::Inline);
    assert_eq!(frame.dpi, 144);
    assert!(t.events().contains(&RuntimeEvent::SuggestionShown {
        at_ms: 1_012,
        latency_ms: 12
    }));

    // Tab takes one word; the rest stays visible
    t.now += 40;
    let reads = t.world().read_requests;
    assert!(matches!(
        t.press(SCAN_TAB, NO_MODS),
        Decision::Swallow(Some(Command::AcceptWord { .. }))
    ));
    assert_eq!(t.world().inserted, vec![" reply,".to_string()]);
    assert_eq!(
        t.world().read_requests,
        reads + 1,
        "the field is read once it has taken the insert"
    );
    // Clear the old picture before the accepted native word can paint through it.
    assert_eq!(t.shown(), None);
    assert!(
        t.world().to_app.is_empty(),
        "the swallowed Tab does not reach the app"
    );

    // the field shows the inserted word: the rest is drawn
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" see you"));
    // the field is re-read while the suggestion is visible
    let before = t.world().read_requests;
    t.wait(10);
    t.wait(super::RECHECK_MS);
    assert_eq!(t.world().read_requests, before + 2);
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" see you"));

    // typing the suggestion's own letters shortens it and asks the engine nothing
    t.type_text(" se");
    assert_eq!(t.shown().as_deref(), Some("e you"));
    assert_eq!(t.world().suggests.len(), 1);
    assert_eq!(
        t.world().view.as_ref().unwrap().caret.unwrap().x,
        100 + 8 * "Thanks for the quick reply, se".len() as i32
    );
}

/// Accepted text goes in as one paste; when the paste cannot be made (the clipboard is busy), it is typed
/// as before, and the logic counts it the same way either path.
#[test]
fn accepted_text_is_pasted_and_typed_only_when_the_paste_is_refused() {
    for refusal in [None, Some(Refusal::InputFailed("could not save or replace the clipboard".into()))] {
        let mut t = T::new("Thanks for the quick");
        t.world().paste_refusal = refusal.clone();
        t.read();
        let id = t.last_id();
        t.engine(done(id, " reply, see you"));
        t.now += 40;
        t.events();
        assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptWord { .. }))));
        let way = if refusal.is_some() { "insert: reply," } else { "paste: reply," };
        assert_eq!(t.world().input_log, [way]);
        t.read();
        assert_eq!(t.world().input_log, [way, "accept-release"]);
        assert_eq!(t.world().before, "Thanks for the quick reply,");
        t.read();
        assert_eq!(t.shown().as_deref(), Some(" see you"));
        let completed: Vec<String> = t
            .events()
            .into_iter()
            .filter_map(|e| match e {
                RuntimeEvent::Completed { text, .. } => Some(text),
                _ => None,
            })
            .collect();
        assert_eq!(completed, [" reply,"], "counted the same way either path");
    }
}

/// The hook thread holds the user's keys from the swallowed accepting key on; the loop lets them go
/// exactly once — right after the paste, or at once when the logic took nothing (an old suggestion), or after the key
/// given back to the application when the text could not go in. Other commands release nothing.
#[test]
fn keys_held_for_an_accepting_key_are_released_once_after_the_paste_or_at_once_without_one() {
    // accepted: released after the paste, once
    let mut t = T::new("Thanks for the quick");
    t.read();
    let id = t.last_id();
    t.engine(done(id, " reply, see you"));
    t.now += 40;
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptWord { .. }))));
    assert_eq!(t.world().input_log, ["paste: reply,"]);
    t.read(); // remainder acknowledgement releases the queue
    assert_eq!(t.world().input_log, ["paste: reply,", "accept-release"]);
    // the reading after it, a timer and the plain keys release nothing more
    t.read();
    t.wait(super::ACCEPT_DISPLAY_FALLBACK_MS);
    t.type_text(" s");
    assert_eq!(t.world().input_log, ["paste: reply,", "accept-release"]);

    // refused by the logic (the suggestion changed meanwhile): nothing pasted, released at once
    let mut t = T::new("Thanks for the quick");
    t.read();
    let id = t.last_id();
    t.engine(done(id, " reply, see you"));
    t.now += 40;
    for command in [
        Command::AcceptWord { lineage: u64::MAX, from: 0, to: 3, space: false },
        Command::AcceptAll { lineage: u64::MAX, from: 0, to: 3 },
    ] {
        t.world().input_log.clear();
        let lease = t.new_accept_lease();
        t.o.on_hook(HookEvent::AcceptCommand { snapshot: 0, command, lease }, t.now);
        let log = t.world().input_log.clone();
        assert!(!log.iter().any(|l| l.starts_with("paste:") || l.starts_with("insert:")), "{log:?}");
        assert_eq!(log.last().map(String::as_str), Some("accept-release"), "{log:?}");
        assert_eq!(log.iter().filter(|l| *l == "accept-release").count(), 1, "{log:?}");
    }

    // the text could not go in: the key given back goes first, the held keys after it, once
    let mut t = T::new("Thanks for the quick");
    t.read();
    let id = t.last_id();
    t.engine(done(id, " reply, see you"));
    t.now += 40;
    t.world().insert_error = Some(InputError::InputRejected);
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptWord { .. }))));
    assert_eq!(t.world().input_log, [format!("key:{SCAN_TAB:#x}"), "accept-release".to_string()]);

    // a command that is not an acceptance releases nothing
    let mut t = T::new("Thanks for the quick");
    t.read();
    t.o.on_hook(HookEvent::Command { snapshot: 0, command: Command::PlainTab }, t.now);
    assert!(!t.world().input_log.iter().any(|l| l == "accept-release"));
}

#[test]
fn fresh_confirmed_remainders_release_three_words_before_the_display_fallback() {
    let mut t = T::new("Thanks for the quick");
    t.read(); t.engine(done(t.last_id(), " reply, see you soon"));
    let began = t.now;
    for expected in ["Thanks for the quick reply,", "Thanks for the quick reply, see", "Thanks for the quick reply, see you"] {
        t.now += 5;
        assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptWord { .. }))));
        assert_eq!(t.world().before, expected);
        assert!(t.o.accept_hold.is_some(), "a worker success alone cannot release the display hold");
        t.now += 1;
        t.world().draw_pending = true;
        t.read();
        assert!(t.o.accept_hold.is_none(), "Completed from matching source already beats300ms in the baseline");
        assert!(t.world().accept_lease.is_some(), "a fresh source still cannot replace a real render acknowledgement");
        t.world().draw_pending = false; t.render_if_ready();
        assert!(t.world().accept_lease.is_none());
    }
    assert_eq!(t.now - began, 18);
    assert_eq!(t.world().inserted, [" reply,", " see", " you"]);
    assert!(t.world().to_app.is_empty(), "none of the accepted Tabs may leak into native application shortcuts");
    t.type_text(" my");
    assert_eq!(t.world().before, "Thanks for the quick reply, see you my");
    assert_eq!(t.world().inserted.len(), 3, "ordinary fast physical typing cannot accept stale continuation");
}

#[test]
fn an_acceptance_lease_polls_worker_and_render_without_an_engine_request() {
    let mut t = T::new("Thanks for the quick");
    t.read();
    t.engine(done(t.last_id(), " reply, see you"));
    assert!(!t.o.engine_busy());
    assert_eq!(t.o.poll_interval_ms(t.now), crate::IDLE_POLL_MS);

    t.world().acceptance_pending = true;
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptWord { .. }))));
    assert!(t.o.pending_accept.is_some());
    assert_eq!(t.o.poll_interval_ms(t.now), crate::BUSY_POLL_MS);
    let deadline = t.world().accept_lease.expect("keyboard lease").deadline_ms;
    assert_eq!(t.o.poll_interval_ms(deadline), crate::IDLE_POLL_MS);

    let request = t.world().accept_jobs.front().unwrap().clone();
    assert!(request.cancellation.begin_mutation());
    t.world().before.push_str(&request.text);
    t.world().draw_pending = true;
    answer_acceptance(&mut t, &request, crate::acceptance::AcceptOutcome {
        mutation: crate::acceptance::MutationRisk::Confirmed,
        result: Ok(()),
    });
    assert!(t.o.pending_accept.is_none());
    t.read();
    assert!(t.o.accept_release_wait);
    assert_eq!(t.o.poll_interval_ms(t.now), crate::BUSY_POLL_MS);
    assert!(t.world().accept_lease.is_some());

    t.world().draw_pending = false;
    t.render_if_ready();
    assert!(t.world().accept_lease.is_none());
    assert_eq!(t.o.poll_interval_ms(t.now), crate::IDLE_POLL_MS);
}

#[test]
fn identical_readings_preserve_the_pending_acceptance_remainder_receipt() {
    let mut t = T::new("Thanks for the quick");
    t.read();
    t.engine(done(t.last_id(), " reply, see you"));
    t.press(SCAN_TAB, NO_MODS);

    t.world().draw_pending = true;
    t.read();
    assert!(t.o.accept_release_wait);
    let receipt = t.o.presentations[0].as_ref().unwrap().0.clone();
    assert_eq!(receipt.status(), crate::PresentationStatus::Pending);
    t.read();
    assert_eq!(t.o.presentations[0].as_ref().unwrap().0.generation, receipt.generation);
    assert!(t.world().accept_lease.is_some());

    receipt.complete(true);
    t.o.finish();
    assert!(t.world().accept_lease.is_none());
    assert!(t.world().offers_at_accept_release[0].is_some());
}

#[test]
fn failed_insertion_invalidates_the_offer_before_replaying_held_tabs() {
    let mut t = T::new("Thanks for the quick");
    t.read();
    let id = t.last_id();
    t.engine(done(id, " reply, see you"));
    t.now += 40;
    t.world().insert_error = Some(InputError::InputRejected);
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptWord { .. }))));
    assert_eq!(t.world().offers_at_accept_release, [None], "replay must not accept the failed insertion's remaining suggestion");
}

/// A fresh reading can start a hidden layout with no render receipt yet. Releasing
/// the acceptance lease there would send a buffered second Tab to the application.
#[test]
fn accepted_word_keeps_keys_held_through_remainder_layout_and_render() {
    use crate::PreviewPreparation::{Pending, Ready};
    let mut t = T::new("Thanks for the quick");
    {
        let mut w = t.world();
        w.reserve_supported = true;
        w.wrap_preparation = Ready { additional_lines: 0 };
        w.reserve_preparation = Ready { additional_lines: 0 };
    }
    t.read();
    t.engine(done(t.last_id(), " reply, see you"));
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptWord { .. }))));
    let lease = t.world().accept_lease.expect("the insertion holds subsequent keys");
    t.world().wrap_preparation = Pending;
    t.read();
    assert!(t.o.presentations[0].is_none(), "hidden layout has no render receipt");
    assert_eq!(t.world().accept_lease, Some(lease), "a missing receipt does not mean layout finished");
    assert_eq!(t.world().input_log, ["paste: reply,"]);
    assert!(!t.world().presentation_checks.as_ref().unwrap().visibility().offered,
        "keeping the keyboard hold must not authorize accepting invisible text");
    t.wait(400);
    t.read();
    assert_eq!(t.world().accept_lease, Some(lease), "layout waits within the original bounded lease");
    {
        let mut w = t.world();
        w.wrap_preparation = Ready { additional_lines: 0 };
        w.wrap_changed = true;
        w.draw_pending = true;
    }
    t.wait(1);
    assert_eq!(t.world().accept_lease, Some(lease), "layout completion still needs fresh source geometry");
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" see you"));
    assert_eq!(t.world().accept_lease, Some(lease), "a render request is not an actual presentation");
    t.world().draw_pending = false;
    t.render_if_ready();
    assert_eq!(t.world().accept_lease, None);
    assert_eq!(t.world().input_log, ["paste: reply,", "accept-release"]);
    assert!(t.world().offers_at_accept_release[0].is_some(), "replay sees the remainder's published offer");
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptWord { .. }))));
    assert_eq!(t.world().inserted, [" reply,", " see"]);
    assert!(t.world().to_app.is_empty());
}

#[test]
fn remainder_layout_cannot_extend_the_acceptance_lease_deadline() {
    use crate::PreviewPreparation::{Pending, Ready};
    let mut t = T::new("Thanks for the quick");
    {
        let mut w = t.world();
        w.reserve_supported = true;
        w.wrap_preparation = Ready { additional_lines: 0 };
        w.reserve_preparation = Ready { additional_lines: 0 };
    }
    t.read();
    t.engine(done(t.last_id(), " reply, see you"));
    t.press(SCAN_TAB, NO_MODS);
    let lease = t.world().accept_lease.unwrap();
    t.world().wrap_preparation = Pending;
    t.read();
    t.now = lease.deadline_ms - 1;
    t.read();
    assert_eq!(t.world().accept_lease, Some(lease));
    t.wait(1);
    assert_eq!(t.world().accept_lease, None, "unresponsive layout cannot hold the keyboard indefinitely");
    assert_eq!(t.world().input_log, ["paste: reply,", "accept-release"]);
    assert_eq!(t.world().offers_at_accept_release, [None], "expiry cannot authorize hidden text");
    t.wait(1);
    assert_eq!(t.world().input_log.len(), 2, "the original acceptance is released exactly once");
}

#[test]
fn remainder_layout_failure_or_focus_change_releases_without_invisible_acceptance() {
    use crate::PreviewPreparation::{Pending, Ready, Unavailable};
    for lose_focus in [false, true] {
        let mut t = T::new("Thanks for the quick");
        {
            let mut w = t.world();
            w.reserve_supported = true;
            w.wrap_preparation = Ready { additional_lines: 0 };
            w.reserve_preparation = Ready { additional_lines: 0 };
        }
        t.read();
        t.engine(done(t.last_id(), " reply, see you"));
        t.press(SCAN_TAB, NO_MODS);
        let lease = t.world().accept_lease.unwrap();
        t.world().wrap_preparation = Pending;
        t.read();
        assert_eq!(t.world().accept_lease, Some(lease));
        if lose_focus {
            let seq = t.world().seq + 1;
            t.o.on_focus_changed(seq, t.now);
        } else {
            {
                let mut w = t.world();
                w.wrap_preparation = Unavailable;
                w.wrap_changed = true;
                w.draw_pending = true;
            }
            t.wait(1);
            t.read();
            assert_eq!(t.world().accept_lease, Some(lease), "fallback still requires a rendered frame");
            t.world().presentations[0].as_ref().unwrap().fail();
            t.o.finish();
        }
        assert_eq!(t.world().accept_lease, None);
        assert!(!t.world().presentation_checks.as_ref().is_some_and(|p| p.visibility().offered));
        assert_eq!(t.world().input_log, ["paste: reply,", "accept-release"]);
        assert_eq!(t.press(SCAN_TAB, NO_MODS), Decision::Pass, "invisible or foreign text never takes Tab");
        assert_eq!(t.world().inserted, [" reply,"]);
    }
}

/// The original 300ms keyboard hold is bounded; the replacement picture needs confirmed post-insertion geometry.
#[test]
fn accepted_text_on_its_way_does_not_redraw_the_hint_until_a_matching_reading() {
    let mut t = T::new("Thanks for the quick");
    t.read();
    let id = t.last_id();
    t.engine(done(id, " reply, see you soon"));
    t.now += 40;
    assert!(matches!(t.press(writepilot_core::keys::SCAN_ABOVE_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptAll { .. }))));
    let frames = t.world().shows.len();
    // the application takes the text letter by letter: readings see it half typed
    t.world().before = "Thanks for the quick re".into();
    t.read();
    t.world().before = "Thanks for the quick reply, se".into();
    t.read();
    assert_eq!(t.world().shows.len(), frames, "no redraw for text half typed");
    t.world().before = "Thanks for the quick reply, see you soon".into();
    t.read();
    assert_eq!(t.shown(), None, "landed: the whole suggestion was taken");

    // A supplier that still shows the old prefix must not put the remainder over the accepted word.
    let mut t = T::new("Thanks for the quick");
    t.read();
    let id = t.last_id();
    t.engine(done(id, " reply, see you"));
    t.now += 40;
    t.world().insert_swallowed = true;
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptWord { .. }))));
    assert_eq!(t.shown(), None);
    t.wait(super::ACCEPT_DISPLAY_FALLBACK_MS - 1);
    assert_eq!(t.shown(), None);
    t.wait(1);
    assert_eq!(t.shown(), None);
    assert_eq!(t.world().input_log.iter().filter(|event| *event == "accept-release").count(), 1,
        "an unavailable caret cannot strand the keyboard hold");
    t.world().before = "Thanks for the quick reply,".into();
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" see you"));
}

#[test]
fn acceptance_fallback_never_draws_the_remainder_at_the_previous_caret() {
    let mut t = T::new("Thanks for the quick");
    t.read();
    t.engine(done(t.last_id(), " reply, see you"));
    // The acceptance worker has finished, but the field supplier still has its old snapshot.
    t.world().insert_swallowed = true;
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptWord { .. }))));
    t.wait(super::ACCEPT_DISPLAY_FALLBACK_MS);
    assert_eq!(t.shown(), None, "the old caret lies inside the word already inserted by the worker");
    t.world().before = "Thanks for the quick reply,".into();
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" see you"));
}

#[test]
fn accepted_geometry_follows_the_unicode_reader_window_without_word_only_matches() {
    let base: String = (0..16_000).map(|i| if i == 0 { '🦙' } else {
        char::from_u32(0x4e00 + i).unwrap()
    }).collect();
    let mut world = World { app: "editor.exe".into(), element: 1, focus: 2,
        before: base.clone(), after: "after".into(), ..World::default() };
    let old = reading_of(&mut world, 1);
    let prefix = format!("{base} ответ,");
    let expected = super::AcceptedGeometry { target: old.target.clone(), prefix: prefix.clone(), original_chars: base.chars().count(),
        after: "after".into() };
    assert!(!expected.matches(&old), "an old caret must not authorize the remainder");
    let drop = prefix.chars().count() - 16_000;
    world.before = prefix.chars().skip(drop).collect();
    let current = reading_of(&mut world, 2);
    assert!(expected.matches(&current), "the exact accepted suffix is present after the bounded window slides");
    world.before = "unrelated answer ответ,".into();
    assert!(!expected.matches(&reading_of(&mut world, 3)), "a matching accepted word alone is insufficient");
    world.before = prefix.chars().skip(drop).collect();
    world.element = 2;
    assert!(!expected.matches(&reading_of(&mut world, 4)), "the original field identity is required");
}

#[test]
fn reply_after_the_field_changed_is_dropped() {
    let mut t = T::new("Dear team, the report");
    t.read();
    let old = t.last_id();
    {
        let mut w = t.world();
        w.element = 2;
        w.focus = 11;
        w.before = "Meeting notes for today".into();
    }
    t.now += 50;
    t.read();
    assert_eq!(t.world().cancels, vec![old]);
    let new = t.last_id();
    assert_ne!(new, old);
    t.engine(word(old, " is ready"));
    t.engine(done(old, " is ready"));
    assert_eq!(
        t.shown(),
        None,
        "a reply for the old field is not shown in the new one"
    );
    t.engine(done(new, " and plans"));
    assert_eq!(t.shown().as_deref(), Some(" and plans"));
}

#[test]
fn refused_input_drops_the_suggestion_and_reports() {
    let mut t = T::new("Please find the attached");
    t.read();
    let id = t.last_id();
    t.engine(done(id, " file for review"));
    assert!(t.shown().is_some());
    t.events();
    // another UIA element in the same native window is focused before the reader notices
    t.world().element = 99;
    let reads = t.world().read_requests;
    let shows = t.world().shows.len();
    assert!(matches!(
        t.press(SCAN_TAB, NO_MODS),
        Decision::Swallow(Some(Command::AcceptWord { .. }))
    ));
    assert!(t.world().inserted.is_empty());
    assert_eq!(
        t.shown(),
        None,
        "nothing stays on screen after the refused insert"
    );
    assert_eq!(
        t.world().shows.len(),
        shows,
        "the rest of the suggestion is not flashed before it goes"
    );
    assert_eq!(t.world().before, "Please find the attached");
    let events = t.events();
    assert!(events.iter().any(|e| matches!(
        e,
        RuntimeEvent::InputFailed {
            action: InputAction::Insert,
            error: InputError::TargetChanged(_)
        }
    )));
    assert_eq!(
        t.world().read_requests,
        reads + 1,
        "the field is read again at once"
    );
    // the next Tab is the application's
    t.now += 20;
    assert_eq!(t.press(SCAN_TAB, NO_MODS), Decision::Pass);
}

#[test]
fn hung_reader_lets_the_snapshot_expire_and_tab_goes_to_the_app() {
    let mut t = T::new("We will meet on Monday");
    t.read();
    let id = t.last_id();
    t.engine(done(id, " morning at ten"));
    assert!(t.shown().is_some());
    // the reader stops answering: re-reads are asked for, none comes
    let reads = t.world().read_requests;
    for _ in 0..3 {
        t.wait(super::RECHECK_MS);
    }
    assert!(t.world().read_requests > reads);
    t.now += 1;
    assert_eq!(t.press(SCAN_TAB, NO_MODS), Decision::Pass);
    assert!(t.world().inserted.is_empty());
    assert_eq!(t.world().to_app, vec![SCAN_TAB]);
}

#[test]
fn key_without_a_later_reading_keeps_tab_with_the_app() {
    let mut t = T::new("The weather today is");
    t.read();
    let id = t.last_id();
    // a key reaches the app; the reply comes before the field was read after it
    t.now += 20;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    t.world().before.push('x');
    let published = t.world().published;
    t.engine(done(id, " sunny and warm"));
    assert_eq!(
        t.world().published,
        published,
        "no snapshot from text the key may have changed"
    );
    t.now += 5;
    { let d = t.press(SCAN_TAB, NO_MODS); assert_not_taken(&mut t, d); }
    assert!(t.world().inserted.is_empty());
    // a reading taken after the key brings the gate back
    t.read();
    assert!(t.world().published > published);
}

#[test]
fn engine_restart_keeps_the_pending_text_and_drops_old_replies() {
    let mut t = T::new("I would like to order");
    t.read();
    let first = t.last_id();
    t.type_text("s");
    let second = t.last_id();
    assert_eq!(t.world().cancels, vec![first]);
    let restarting = EngineState::Restarting {
        accelerator: Accelerator::Cpu,
        generation: 1,
        reason: "hang".into(),
    };
    t.engine(Event::State(restarting.clone()));
    assert!(
        t.events()
            .contains(&RuntimeEvent::Engine(EngineStatus::State(restarting)))
    );
    // the cancelled request's words still arrive from the old worker
    t.engine(word(first, " pizza"));
    t.engine(Event::Finished {
        id: first,
        outcome: Outcome::Superseded,
    });
    assert_eq!(t.shown(), None);
    // the new worker answers the newest text under its old number
    t.engine(done(second, " two coffees"));
    assert_eq!(t.shown().as_deref(), Some(" two coffees"));
    assert!(!t.world().shows.iter().any(|s| s.contains("pizza")));
}

#[test]
fn ctrl_d_reports_rewrite_only_where_it_is_confirmed() {
    let mut t = T::new("this sentence need fixing");
    t.world().has_selection = true;
    t.read();
    t.now += 10;
    assert_eq!(
        t.press(SCAN_D, CTRL),
        Decision::Pass,
        "without confirmed access Ctrl+D stays with the app"
    );
    assert!(
        !t.events()
            .iter()
            .any(|e| matches!(e, RuntimeEvent::RewriteStarted { .. }))
    );
    t.world().access = RewriteAccess {
        selection: true,
        restore_selection: true,
        replace: true,
        elevated: false,
    };
    t.read();
    t.now += 10;
    assert!(matches!(
        t.press(SCAN_D, CTRL),
        Decision::Swallow(Some(Command::Rewrite))
    ));
    let started = t.events().into_iter().find_map(|e| match e {
        RuntimeEvent::RewriteStarted { text, caret, .. } => Some((text, caret)),
        _ => None,
    });
    let (text, caret) = started.expect("a Rewrite started");
    assert_eq!(text, "");
    assert_eq!(caret.map(|c| c.y), Some(200));
}

#[test]
fn older_reading_is_dropped() {
    let mut t = T::new("Hello again my friend");
    t.read();
    let stale = reading_of(&mut t.world(), t.now);
    t.world().before.push_str(" and");
    t.read();
    let requests = t.world().suggests.len();
    t.o.on_reading(stale, t.now);
    assert_eq!(
        t.world().suggests.len(),
        requests,
        "a reading older than the last one changes nothing"
    );
    assert_eq!(
        t.world().suggests.last().unwrap().1,
        "Hello again my friend and"
    );
}

#[test]
fn mirror_window_when_text_follows_the_caret() {
    let mut t = T::new("Call me when yo");
    {
        let mut w = t.world();
        w.after = " tomorrow".into();
    }
    let settings = Settings {
        suggest: writepilot_core::suggest::Settings {
            complete_inside: true,
            ..Default::default()
        },
        ..Settings::default()
    };
    t.o.apply(settings, t.now);
    t.read();
    // inside the text a suggestion comes after typing at the place
    t.type_text("u");
    let id = t.last_id();
    t.engine(done(id, " can"));
    assert_eq!(
        t.world().view.as_ref().unwrap().placement,
        Placement::Mirror
    );
}

#[test]
fn hint_frame_knows_the_text_on_the_lines_below() {
    // a Claude field, the caret at the end of a paragraph with the next one below;
    // the hint stays in the line, and the window learns how far a wrapped hint may go down
    for (after, free) in [("\n«У других» я имел в виду", Some(0)), ("\n\nnext", Some(1)), ("", None), ("\n \n", None)] {
        let mut t = T::new("С новым пунктом 10 тоже согла");
        t.world().after = after.into();
        t.read();
        let id = t.last_id();
        t.engine(done(id, "сен, я бы хотел"));
        let frame = t.world().view.clone().unwrap();
        assert_eq!((frame.placement, frame.free_lines_below), (Placement::Inline, free), "after {after:?}");
        assert_eq!(crate::view::to_request(&frame).unwrap().free_lines_below, free, "after {after:?}");
    }
}

#[test]
fn diagnostics_events_report_field_silence_and_accessibility() {
    let mut t = T::new("ok");
    let mut r = reading_of(&mut t.world(), t.now);
    r.accessibility_setup_needed = true;
    r.field.app = "Code.exe".into();
    t.o.on_reading(r, t.now);
    let events = t.events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, RuntimeEvent::Field(f) if f.app == "Code.exe" && f.caret_known))
    );
    assert!(events.iter().any(|e| matches!(e, RuntimeEvent::AccessibilitySetup { app, setup_needed: true, .. } if app == "Code.exe")));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, RuntimeEvent::Silence(Some(_))))
    );
}

#[test]
fn loop_thread_carries_readings_and_engine_replies() {
    let w: W = Arc::new(Mutex::new(World {
        app: "notepad.exe".into(),
        element: 1,
        focus: 10,
        before: "See you at the".into(),
        next_id: 100,
        ..World::default()
    }));
    let (tx, events) = channel();
    let (feed_tx, feed_rx) = channel();
    let ww = w.clone();
    let runtime = crate::spawn(
        Settings::default(),
        tx,
        move |feed| {
            feed_tx.send(feed).unwrap();
            (
                Hook(ww.clone()),
                Reader(ww.clone()),
                Model(ww.clone()),
                View(ww.clone()),
                services(&ww),
            )
        },
        writepilot_hook::now_ms,
    );
    let feed = feed_rx.recv().unwrap();
    let r = reading_of(&mut w.lock().unwrap(), writepilot_hook::now_ms());
    assert!(feed.send(crate::Input::Reading(Box::new(r))));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while w.lock().unwrap().suggests.is_empty() && std::time::Instant::now() < deadline {
        std::thread::yield_now();
    }
    w.lock().unwrap().pending.push_back(done(101, " station"));
    // The renderer acknowledges its actual draw in a separate turn from show().
    while w.lock().unwrap().presentations[0].is_none() && std::time::Instant::now() < deadline {
        std::thread::yield_now();
    }
    w.lock().unwrap().presentations[0].as_ref().expect("render request").complete(true);
    let shown = loop {
        match events.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(RuntimeEvent::SuggestionShown { .. }) => break true,
            Ok(_) => {}
            Err(_) => break false,
        }
    };
    assert!(shown, "the reply polled from the engine is shown");
    // The event now follows the exact render acknowledgement.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while w.lock().unwrap().view.is_none() && std::time::Instant::now() < deadline {
        std::thread::yield_now();
    }
    assert_eq!(
        w.lock()
            .unwrap()
            .view
            .as_ref()
            .map(|f| f.text.clone())
            .as_deref(),
        Some(" station")
    );
    drop(runtime);
    assert!(
        !feed.send(crate::Input::Reading(Box::new(reading_of(
            &mut w.lock().unwrap(),
            0
        )))),
        "the loop has ended"
    );
}

#[test]
fn emoji_picker_is_drawn_and_tab_replaces_the_short_name_in_the_field() {
    let mut t = T::new("Это было так смешно");
    t.read();
    t.type_text(" :joy");
    let list = t.world().list.clone().expect("the picker is drawn");
    assert_eq!(list.list.kind, ListKind::Emoji);
    assert_eq!(list.list.items[0].text, "😂");
    assert_eq!(
        (list.dpi, list.caret.map(|c| c.x)),
        (
            144,
            Some(100 + 8 * "Это было так смешно :joy".chars().count() as i32)
        )
    );
    t.now += 30;
    assert!(matches!(
        t.press(SCAN_TAB, NO_MODS),
        Decision::Swallow(Some(Command::ApplySwap { .. }))
    ));
    assert_eq!(
        t.world().before,
        "Это было так смешно 😂",
        "four backspaces, then the emoji"
    );
    assert_eq!(
        t.world().to_app,
        vec![SCAN_LETTER; 5]
            .into_iter()
            .chain([SCAN_BACKSPACE; 4])
            .collect::<Vec<_>>()
    );
    assert_eq!(t.world().list, None);
    assert!(
        !t.events()
            .iter()
            .any(|e| matches!(e, RuntimeEvent::InputFailed { .. }))
    );
}

#[test]
fn word_alternatives_go_to_the_engine_come_back_as_a_list_and_a_pick_is_counted() {
    let mut settings = Settings::default().suggest;
    settings.labs.alternatives = LabFeature {
        enabled: true,
        mode: ShowMode::Pause,
        delay_ms: 800,
        key: None,
    };
    let mut t = T::with(settings, "Thanks for the ");
    t.read();
    t.engine(done(101, "quick reply"));
    assert_eq!(t.shown().as_deref(), Some("quick reply"));
    t.wait(800);
    let (id, kind, typed) = t
        .world()
        .labs
        .last()
        .cloned()
        .expect("alternatives asked for");
    assert_eq!(
        (kind, typed.as_str()),
        ("alts", "Thanks for the"),
        "the engine continues after the last whole word"
    );
    let (alts_stable, stable) = {
        let w = t.world();
        (w.alts_stables.last().cloned(), w.stables.last().cloned())
    };
    assert!(stable.is_some());
    assert_eq!(
        alts_stable, stable,
        "with the stable start of the suggestion, apart from the typed text"
    );
    // a word event under the alternatives number is not a suggestion
    t.engine(word(id, "nonsense"));
    assert_eq!(t.shown().as_deref(), Some("quick reply"));
    let alt = |w: &str| Alternative {
        word: w.into(),
        probability: 0.2,
    };
    t.engine(Event::Alternatives {
        id,
        words: vec![alt("fast"), alt("kind")],
    });
    let list = t.world().list.clone().expect("the alternatives are drawn");
    assert_eq!(list.list.kind, ListKind::Strip);
    assert!(list.list.items.iter().any(|i| i.text == "fast"));
    t.read(); // the periodic re-read keeps the hook's snapshot fresh while the list is visible
    t.now += 30;
    assert!(matches!(
        t.press(0x03, NO_MODS), // `2`: the second shown place of the strip, the other word
        Decision::Swallow(Some(_))
    ));
    assert_eq!(list.list.items[1].text, "fast");
    assert_eq!(
        t.world().inserted.last().map(String::as_str),
        Some(list.list.items[1].text.as_str())
    );
    t.read();
    let picked = list.list.items[1].text.clone();
    assert!(
        t.events().iter().any(|e| matches!(e, RuntimeEvent::Completed { exe, text, .. } if exe == "notepad.exe" && *text == picked)),
        "Statistics hears of the pick"
    );
}

/// The strip of a misspelled word the caret was clicked into; place 2 (its digit) replaces the
/// whole word, its letters after the caret too, as `Tab` does.
#[test]
fn place_two_of_the_strip_replaces_the_whole_word_under_the_caret() {
    let mut settings = Settings::default().suggest;
    settings.complete_inside = true;
    settings.labs.alternatives = LabFeature { enabled: true, mode: ShowMode::Pause, delay_ms: 800, key: None };
    let mut t = T::with(settings, "We talked about the isseus and");
    t.o.set_speller(Arc::new(writepilot_core::typo::Speller::builtin()));
    t.read();
    t.now += 2_000;
    {
        let mut w = t.world();
        w.before = "We talked about the iss".into();
        w.after = "eus and".into();
    }
    t.read();
    assert!(t.world().fix.as_ref().is_some_and(|(typed, fix)| typed == "isseus" && fix == "issues"), "{:?}", t.world().fix);
    t.wait(800);
    t.read();
    let list = t.world().list.clone().expect("the strip is drawn");
    assert_eq!(list.list.kind, ListKind::Strip);
    assert_eq!(list.list.items.iter().take(2).map(|i| i.text.as_str()).collect::<Vec<_>>(), ["«isseus»", "issues"]);
    t.now += 30;
    assert!(matches!(t.press(0x03, NO_MODS), Decision::Swallow(Some(_))), "digit 2");
    let w = t.world();
    assert_eq!((w.before.as_str(), w.after.as_str()), ("We talked about the issues", " and"), "{:?}", w.input_log);
}

/// A click on a place of the strip types its word into the field like its digit, without a held
/// key (a replacement of nothing), and a click once the strip is gone does nothing.
#[test]
fn a_click_on_a_place_of_the_strip_types_its_word() {
    let mut settings = Settings::default().suggest;
    settings.labs.alternatives = LabFeature { enabled: true, mode: ShowMode::Pause, delay_ms: 800, key: None };
    let mut t = T::with(settings, "Thanks for the ");
    t.read();
    t.engine(done(101, "quick reply"));
    t.wait(800);
    let id = t.world().labs.last().cloned().expect("alternatives asked for").0;
    let alt = |w: &str| Alternative { word: w.into(), probability: 0.2 };
    t.engine(Event::Alternatives { id, words: vec![alt("fast"), alt("kind")] });
    let list = t.world().list.clone().expect("the strip is drawn");
    assert_eq!(list.list.items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>(), ["quick", "fast"]);
    t.read();
    let ticket = t.world().list.as_ref().map_or(0, |l| l.list.ticket);
    t.world().list_clicks.push((ticket, 1));
    t.o.pump_list(t.now);
    assert_eq!(t.world().inserted.last().map(String::as_str), Some("fast"));
    assert_eq!(t.world().before, "Thanks for the fast");
    assert_eq!(t.world().list, None);
    let typed = t.world().inserted.len();
    t.world().list_clicks.push((ticket, 0));
    t.o.pump_list(t.now);
    assert_eq!(t.world().inserted.len(), typed, "no strip, no input");
}

/// A click names the strip it went down on; released after another strip
/// with the same places took its place, it chooses nothing (it would type a word the user did not see).
#[test]
fn a_click_on_a_strip_already_replaced_chooses_nothing() {
    let mut settings = Settings::default().suggest;
    settings.labs.alternatives = LabFeature { enabled: true, mode: ShowMode::Pause, delay_ms: 800, key: None };
    let mut t = T::with(settings, "Thanks for the ");
    t.read();
    t.engine(done(101, "quick reply"));
    t.wait(800);
    let id = t.world().labs.last().cloned().expect("alternatives asked for").0;
    let alt = |w: &str| Alternative { word: w.into(), probability: 0.2 };
    t.engine(Event::Alternatives { id, words: vec![alt("fast"), alt("kind")] });
    let old = t.world().list.as_ref().map(|l| l.list.ticket).expect("the strip is drawn");
    t.read();
    t.world().list_clicks.push((old.wrapping_add(1), 1));
    t.o.pump_list(t.now);
    assert_eq!(t.world().inserted.len(), 0, "a click on another strip types nothing");
    assert!(t.world().list.is_some(), "the strip stays");
    t.world().list_clicks.push((old, 1));
    t.o.pump_list(t.now);
    assert_eq!(t.world().inserted.last().map(String::as_str), Some("fast"), "a click on this strip types its word");
}

/// A click on place 2 types the suggestion's word as WritePilot's own input; until the field is read
/// after it the rest of the suggestion is not drawn at the caret from before the word (it would lie over the word),
/// the hint on screen is put away as when the user types; the reading after the input draws the rest.
#[test]
fn a_click_on_the_suggestion_word_draws_the_rest_only_after_the_field_is_read() {
    let mut settings = Settings::default().suggest;
    settings.labs.alternatives = LabFeature { enabled: true, mode: ShowMode::Pause, delay_ms: 800, key: None };
    let mut t = T::with(settings, "Thanks for the ");
    t.read();
    t.engine(done(101, "quick reply"));
    t.wait(800);
    let id = t.world().labs.last().cloned().expect("alternatives asked for").0;
    let alt = |w: &str| Alternative { word: w.into(), probability: 0.2 };
    t.engine(Event::Alternatives { id, words: vec![alt("fast"), alt("kind")] });
    assert!(t.world().list.is_some(), "the strip is drawn");
    t.read();
    let frames = t.world().shows.len();
    let old = t.world().presentations[0].clone().expect("the hint is presented");
    let ticket = t.world().list.as_ref().map_or(0, |l| l.list.ticket);
    t.world().list_clicks.push((ticket, 0));
    t.o.pump_list(t.now);
    t.render_if_ready();
    assert_eq!(t.world().inserted.last().map(String::as_str), Some("quick"));
    assert_eq!(t.world().before, "Thanks for the quick");
    assert_eq!(t.world().shows.len(), frames, "no frame from the caret before the clicked word");
    assert_eq!(old.status(), crate::PresentationStatus::Revoked, "the hint on screen is readied for the input as for a typed key");
    t.now += 10;
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" reply"), "the reading after the input draws the rest");
}

/// A drop the loop hears is drawn again with its place, so the overlay's
/// knowledge of the place and the loop's agree; «Вернуть к курсору» right after the first drag, without a show of the
/// strip between, then brings the strip back to the caret.
#[test]
fn return_to_the_caret_right_after_a_drag_brings_the_strip_back() {
    let mut settings = Settings::default().suggest;
    settings.labs.alternatives = LabFeature { enabled: true, mode: ShowMode::Pause, delay_ms: 800, key: None };
    let mut t = T::with(settings.clone(), "Thanks for the ");
    t.read();
    t.engine(done(101, "quick reply"));
    t.wait(800);
    let id = t.world().labs.last().cloned().expect("alternatives asked for").0;
    let alt = |w: &str| Alternative { word: w.into(), probability: 0.2 };
    t.engine(Event::Alternatives { id, words: vec![alt("fast"), alt("kind")] });
    assert_eq!(t.world().list.as_ref().map(|l| l.strip_at), Some(None), "the strip at the caret");
    t.world().strip_moves.push((300, 40));
    t.o.pump_list(t.now);
    assert!(t.events().iter().any(|e| matches!(e, RuntimeEvent::StripMoved { at: (300, 40) })));
    assert_eq!(t.world().list.as_ref().map(|l| l.strip_at), Some(Some((300, 40))), "the drop is drawn with its place");
    t.o.apply(Settings { suggest: settings, strip_at: None, ..Settings::default() }, t.now);
    assert_eq!(t.world().list.as_ref().map(|l| l.strip_at), Some(None), "back at the caret");
}

// --- data sources and Rewrite ---

const NOON: i64 = 1_762_948_800_000;

fn today() -> Day {
    Day::local(NOON, 0)
}

/// A selection Rewrite may work on, read by the field reader.
fn select(t: &mut T, selected: &str) {
    {
        let mut w = t.world();
        w.has_selection = true;
        w.selected = selected.into();
        w.access = RewriteAccess {
            selection: true,
            restore_selection: true,
            replace: true,
            elevated: false,
        };
    }
    t.read();
    t.now += 10;
}

/// The Rewrite requests the engine got: number and data text.
fn rewrites(t: &T) -> Vec<(u64, String)> {
    t.world()
        .labs
        .iter()
        .filter(|(_, kind, _)| *kind == "rewrite")
        .map(|(id, _, text)| (*id, text.clone()))
        .collect()
}

fn token(id: u64, text: &str) -> Event {
    Event::Token {
        id,
        text: text.into(),
    }
}

/// `Ctrl+D` on the selection, then «Improve» chosen in the window (the opening alone asks nothing);
/// returns the engine number of the variant's request.
fn start_rewrite(t: &mut T, selected: &str) -> u64 {
    start_rewrite_with(t, selected, writepilot_core::rewrite::Action::Improve)
}

/// `start_rewrite` with another action.
fn start_rewrite_with(t: &mut T, selected: &str, action: writepilot_core::rewrite::Action) -> u64 {
    open_rewrite(t, selected);
    t.o.rewrite_action(action, t.now);
    rewrites(t).last().expect("a Rewrite request").0
}

/// `Ctrl+D` on the selection: the window opens with the text and nothing goes to the model.
fn open_rewrite(t: &mut T, selected: &str) {
    select(t, selected);
    let before = rewrites(t).len();
    assert!(matches!(
        t.press(SCAN_D, CTRL),
        Decision::Swallow(Some(Command::Rewrite))
    ));
    assert_eq!(rewrites(t).len(), before, "opening the window asks nothing of the model");
}

#[test]
fn stale_rewrite_ui_accept_and_cancel_cannot_touch_a_new_capture_or_revision() {
    for stale_session in [true, false] {
        for accept in [true, false] {
            let mut t = T::new("Note: ");
            t.read();
            start_rewrite(&mut t, "first selection need fixing");
            let first = t.o.rewrite.as_ref().unwrap().id;
            t.o.rewrite_cancel(t.now);
            let id = start_rewrite(&mut t, "second selection need fixing");
            t.engine(done(id, "Second selection needs fixing."));
            let session = t.o.rewrite.as_ref().unwrap();
            let (current, revision) = (session.id, session.revision);
            let stale = if stale_session { (first, revision) } else { (current, revision - 1) };
            if accept {
                t.o.rewrite_accept_for(stale.0, stale.1, t.now);
                assert!(t.world().replaced.is_empty(), "stale UI must not replace another capture/action");
                t.o.rewrite_accept_for(current, revision, t.now);
                assert_eq!(t.world().replaced, ["Second selection needs fixing."]);
            } else {
                t.o.rewrite_cancel_for(first, t.now);
                assert_eq!(t.o.rewrite.as_ref().map(|s|s.id), Some(current));
                t.o.rewrite.as_mut().unwrap().revision += 1;
                t.o.rewrite_cancel_for(current, t.now);
                assert!(t.o.rewrite.is_none());
            }
        }
    }
}

#[test]
fn spelling_dictionary_holds_and_rejects_a_changed_term_before_display_or_replacement() {
    let words = writepilot_core::spelling::Words::try_from(vec!["пайтон".into()]).unwrap();
    let mut t = T::full(Settings { spellcheck_words: words, ..Settings::default() }, "Note: ", Vec::new());
    t.read();
    let id = start_rewrite(&mut t, "Я изучаю Пайтон каждый день.");
    t.events();
    t.engine(token(id, "Я ежедневно изучаю Python."));
    assert!(!t.events().iter().any(|event| matches!(event, RuntimeEvent::RewriteToken { .. })), "unchecked protected text must not be displayed");
    t.engine(done(id, "Я ежедневно изучаю Python."));
    assert!(t.events().iter().any(|event| matches!(event, RuntimeEvent::RewriteFailed { reason } if reason == "spelling_dictionary_changed")));
    t.press(SCAN_TAB, NO_MODS);
    assert!(t.world().replaced.is_empty());
}

#[test]
fn spelling_dictionary_single_word_styles_keep_the_source_without_asking_the_model() {
    use writepilot_core::rewrite::{Action, Tone};
    for action in [Action::Improve, Action::Fix, Action::Tone(Tone::Professional), Action::Shorter, Action::Longer] {
        let words = writepilot_core::spelling::Words::try_from(vec!["пайтон".into()]).unwrap();
        let mut t = T::full(Settings { spellcheck_words: words, ..Settings::default() }, "Note: ", Vec::new());
        t.read();
        open_rewrite(&mut t, "Пайтон");
        t.o.rewrite_action(action, t.now);
        assert!(rewrites(&t).is_empty(), "a protected single word has no style rewrite");
        assert!(t.events().iter().any(|event| matches!(event, RuntimeEvent::RewriteDone { text } if text == "Пайтон")));
        assert!(t.world().replaced.is_empty(), "choosing an action does not change the field");
    }
}

#[test]
fn spelling_dictionary_accepts_a_preserved_term_and_keeps_translation_and_custom_explicit() {
    use writepilot_core::rewrite::{Action, TranslationLanguage};
    for (action, source, variant) in [
        (Action::Improve, "Я изучаю Пайтон каждый день.", "Каждый день я изучаю Пайтон."),
        (Action::Translate(TranslationLanguage::English), "Пайтон", "Python"),
        (Action::Custom("Use its English name".into()), "Пайтон", "Python"),
    ] {
        let words = writepilot_core::spelling::Words::try_from(vec!["пайтон".into()]).unwrap();
        let mut t = T::full(Settings { spellcheck_words: words, ..Settings::default() }, "Note: ", Vec::new());
        t.read();
        open_rewrite(&mut t, source);
        t.o.rewrite_action(action, t.now);
        let id = rewrites(&t).last().expect("the action asks for a real variant").0;
        t.engine(token(id, variant));
        t.engine(done(id, variant));
        assert!(t.events().iter().any(|event| matches!(event, RuntimeEvent::RewriteDone { text } if text == variant)));
        assert!(matches!(t.press(SCAN_ENTER, NO_MODS), Decision::Swallow(_)));
        assert_eq!(t.world().replaced, [variant]);
    }
}

#[test]
fn translation_dictionary_matches_the_result_language_and_keeps_manual_overrides() {
    use writepilot_core::{rewrite::{Action, TranslationLanguage::{English, Russian}}, spelling::Language};
    for (language, target, variant, accepted) in [
        ("ru", Russian, "Python помогает нашей команде.", false),
        ("ru", Russian, "Пайтон помогает нашей команде.", true),
        ("ru", English, "Python helps our team.", true),
        ("en", English, "Python helps our team.", false),
        ("any", English, "Python helps our team.", false),
        ("und", English, "Python helps our team.", true),
    ] {
        let mut settings = Settings::default();
        settings.spellcheck_words.set_in("Пайтон", &Language::from_tag(language).unwrap(), true).unwrap();
        let mut t = T::full(settings, "Note: ", Vec::new());
        t.read();
        open_rewrite(&mut t, "Пайтон нужен нашей команде.");
        t.o.rewrite_action(Action::Translate(target), t.now);
        let id = rewrites(&t).last().unwrap().0;
        t.events();
        t.engine(token(id, variant));
        t.engine(done(id, variant));
        let events = t.events();
        assert_eq!(events.iter().any(|event| matches!(event, RuntimeEvent::RewriteDone { .. })), accepted, "{language}/{target:?}");
        t.press(SCAN_ENTER, NO_MODS);
        assert_eq!(t.world().replaced, if accepted {vec![variant.to_owned()]} else {Vec::<String>::new()});
        if !accepted {
            assert!(!events.iter().any(|event| matches!(event, RuntimeEvent::RewriteToken { .. })), "unchecked translation cannot leak into the view");
        }
    }
}

#[test]
fn spelling_dictionary_guess_uses_the_capture_rule_without_a_model_request() {
    let mut settings = Settings::default();
    settings.suggest.rules.set(writepilot_core::rules::RuleKey::App("notepad".into()),
        writepilot_core::rules::AppRule { language: Some("fr-FR".into()), ..Default::default() });
    let mut t = T::full(settings, "Note: ", Vec::new());
    t.read();
    open_rewrite(&mut t, "bonjour");
    assert!(t.events().iter().any(|event| matches!(event, RuntimeEvent::RewriteStarted {
        word_selected: true, spelling_language, ..
    } if spelling_language.tag() == "fr")));
    assert!(rewrites(&t).is_empty());
}

#[test]
fn spelling_dictionary_single_word_translation_identity_only_matches_its_result_language() {
    use writepilot_core::rewrite::{Action, TranslationLanguage::{English, Russian}};
    let mut settings = Settings::default();
    settings.spellcheck_words.set("Пайтон", true).unwrap();
    let mut t = T::full(settings, "Note: ", Vec::new());
    t.read();
    open_rewrite(&mut t, "Пайтон");
    t.o.rewrite_action(Action::Translate(Russian), t.now);
    assert!(rewrites(&t).is_empty());
    assert!(t.events().iter().any(|event| matches!(event, RuntimeEvent::RewriteDone { text } if text == "Пайтон")));
    t.o.rewrite_action(Action::Translate(English), t.now);
    let id = rewrites(&t).last().unwrap().0;
    t.engine(done(id, "Python"));
    t.press(SCAN_ENTER, NO_MODS);
    assert_eq!(t.world().replaced, ["Python"]);
}

#[test]
fn opening_the_rewrite_window_asks_nothing_until_an_action_is_chosen() {
    let mut t = T::new("Note: ");
    t.read();
    open_rewrite(&mut t, "this sentence need fixing");
    let events = t.events();
    assert!(events.iter().any(|e| matches!(e,
        RuntimeEvent::RewriteStarted { text, .. } if text == "this sentence need fixing")), "the window shows the text");
    assert!(!events.iter().any(|e| matches!(e, RuntimeEvent::RewriteFailed { .. })));
    // Enter and Tab have nothing to replace with and stay out of the application; the text is untouched
    assert!(matches!(t.press(SCAN_ENTER, NO_MODS), Decision::Swallow(_)));
    t.o.rewrite_accept(t.now);
    assert!(t.world().replaced.is_empty());
    assert!(rewrites(&t).is_empty(), "nothing goes to the model before a choice");
    // a choice asks for its variant
    t.o.rewrite_action(writepilot_core::rewrite::Action::Fix, t.now);
    let asked = rewrites(&t);
    assert_eq!(asked.len(), 1);
    assert!(asked[0].1.contains("this sentence need fixing"));
}

#[test]
fn translation_headings_do_not_cancel_the_engine_before_the_model_ends() {
    use writepilot_core::rewrite::{Action, TranslationLanguage};
    let ru = "План:\nВариант 1:\nПервый пункт.\nВариант 2:\nВторой пункт.";
    let en = "Plan:\nOption 1:\nFirst item.\nOption 2:\nSecond item.";
    for (source, translated, target) in [(ru, en, TranslationLanguage::English), (en, ru, TranslationLanguage::Russian)] {
        let mut t = T::new("Note: ");
        t.read();
        open_rewrite(&mut t, source);
        t.o.rewrite_action(Action::Translate(target), t.now);
        let id = rewrites(&t).last().unwrap().0;
        t.events();
        for c in translated.chars() {
            t.engine(token(id, &c.to_string()));
        }
        assert!(!t.world().cancels.contains(&id), "translated headings are content, not a second variant");
        assert!(!t.events().iter().any(|e| matches!(e, RuntimeEvent::RewriteDone { .. })));
        t.engine(done(id, translated));
        assert!(t.events().contains(&RuntimeEvent::RewriteDone { text: translated.into() }));
    }
}

#[test]
fn rewrite_streams_the_variant_and_replaces_the_text_once_confirmed() {
    let mut t = T::new("Note: ");
    t.read();
    let id = start_rewrite(&mut t, "this sentence need fixing");
    let events = t.events();
    assert!(events.iter().any(|e| matches!(e,
        RuntimeEvent::RewriteStarted { text, dpi: 144, .. } if text == "this sentence need fixing")));
    assert!(
        rewrites(&t)[0].1.contains("this sentence need fixing"),
        "the captured text goes to the model"
    );
    t.engine(token(id, "This sentence "));
    t.engine(token(id, "needs fixing."));
    t.engine(done(id, "This sentence needs fixing."));
    let events = t.events();
    let tokens: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            RuntimeEvent::RewriteToken { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    // the trailing space waits for the next piece: the end of a piece may still turn out to be a wrapper
    assert_eq!(tokens, ["This sentence", " needs fixing."]);
    assert!(events.contains(&RuntimeEvent::RewriteDone {
        text: "This sentence needs fixing.".into()
    }));
    assert!(
        t.world().shows.iter().all(|s| !s.contains("needs fixing")),
        "a Rewrite variant is never shown as a suggestion"
    );

    t.o.rewrite_accept(t.now);
    assert_eq!(t.world().replaced, ["This sentence needs fixing."]);
    assert!(t.events().contains(&RuntimeEvent::RewriteReplaced {
        text: "This sentence needs fixing.".into()
    }));
    let stats = t.o.statistics(today(), today()).unwrap();
    assert_eq!(
        stats.by_place,
        [(
            "notepad".to_string(),
            Count {
                completed: 0,
                rewritten: 4
            }
        )]
    );
    t.o.rewrite_accept(t.now);
    assert_eq!(t.world().replaced.len(), 1, "the Rewrite is over");
}

#[test]
fn rewrite_refused_when_the_field_changed_keeps_the_variant_for_copying() {
    let mut t = T::new("Note: ");
    t.read();
    let id = start_rewrite(&mut t, "this sentence need fixing");
    t.engine(done(id, "This sentence needs fixing."));
    t.world().after.push_str(" and more typed meanwhile");
    t.events();
    t.o.rewrite_accept(t.now);
    assert!(
        t.world().replaced.is_empty(),
        "a changed field is not touched"
    );
    let refused = t.events().into_iter().find_map(|e| match e {
        RuntimeEvent::RewriteRefused {
            reason,
            kind,
            variant,
            partial,
        } => Some((reason, kind, variant, partial)),
        _ => None,
    });
    let (reason, kind, variant, partial) = refused.expect("a refusal");
    assert!(reason.contains("changed"), "{reason}");
    assert_eq!(
        kind,
        crate::RewriteRefusal::FieldChanged,
        "the window names it"
    );
    assert_eq!(variant, "This sentence needs fixing.");
    assert_eq!(partial, None);
    assert_eq!(
        t.o.statistics(today(), today()).unwrap().total,
        Count::default(),
        "a variant left for copying is not counted"
    );
    // the window still holds the variant: Esc closes it and no request is left in the engine
    let requests = rewrites(&t).len();
    t.o.rewrite_cancel(t.now);
    t.o.rewrite_accept(t.now);
    assert!(t.world().replaced.is_empty());
    assert_eq!(rewrites(&t).len(), requests);
}

#[test]
fn enter_while_the_variant_is_coming_replaces_it_once_complete() {
    let mut t = T::new("Note: ");
    t.read();
    let id = start_rewrite(&mut t, "fix me please now");
    t.engine(token(id, "Please "));
    t.o.rewrite_accept(t.now);
    assert!(
        t.world().replaced.is_empty(),
        "half a variant is never put in"
    );
    t.engine(done(id, "Please fix me now."));
    assert_eq!(t.world().replaced, ["Please fix me now."]);
}

#[test]
fn another_action_cancels_the_variant_under_way_and_a_bad_instruction_changes_nothing() {
    let mut t = T::new("Note: ");
    t.read();
    let first = start_rewrite(&mut t, "fix me please now");
    t.events();
    t.o.rewrite_action(writepilot_core::rewrite::Action::Shorter, t.now);
    assert!(t.world().cancels.contains(&first));
    let second = rewrites(&t).last().unwrap().0;
    assert_ne!(second, first);
    assert!(t.events().iter().any(|e| matches!(e, RuntimeEvent::RewriteRestarted { .. })));
    t.o.rewrite_action(
        writepilot_core::rewrite::Action::Custom("   ".into()),
        t.now,
    );
    assert!(
        t.events()
            .iter()
            .any(|e| matches!(e, RuntimeEvent::RewriteFailed { .. }))
    );
    assert!(
        !t.world().cancels.contains(&second),
        "the variant under way stays"
    );
    assert_eq!(rewrites(&t).last().unwrap().0, second);
    // the old request's late tokens are not the variant
    t.engine(token(first, "stale"));
    t.engine(done(second, "Fix it."));
    t.o.rewrite_accept(t.now);
    assert_eq!(t.world().replaced, ["Fix it."]);
}

#[test]
fn rewrite_refused_by_the_capture_leaves_the_text_and_frees_the_labs() {
    let mut t = T::new("Note: ");
    t.read();
    select(&mut t, "fix me please now");
    // focus moved between the reading and Ctrl+D
    t.world().focus = 99;
    assert!(matches!(
        t.press(SCAN_D, CTRL),
        Decision::Swallow(Some(Command::Rewrite))
    ));
    assert!(rewrites(&t).is_empty());
    assert!(
        t.events().iter().any(
            |e| matches!(e, RuntimeEvent::RewriteFailed { reason } if reason.contains("focus"))
        )
    );
}

fn with_screen() -> Settings {
    Settings {
        sources: crate::ContextSettings {
            screen: true,
            clipboard: true,
        },
        ..Settings::default()
    }
}

#[test]
fn screen_text_that_comes_for_another_field_is_ignored() {
    let mut t = T::full(with_screen(), "Hello there my", Vec::new());
    t.read();
    let (first, area, _) = t.world().captures[0].clone();
    assert_eq!(
        area,
        Rect {
            x: 100,
            y: 190,
            w: 1900,
            h: 210
        },
        "the capture is around the field"
    );
    assert!(t.events().contains(&RuntimeEvent::Recognizing(true)));
    t.world().element = 2;
    t.read();
    let second = t.world().captures[1].0;
    assert_ne!(first, second);
    t.o.on_screen(first, "Anna: from the old chat".into(), t.now);
    assert!(
        t.world().stables.iter().all(|s| !s.contains("old chat")),
        "the first field's screen never reaches the second field's request"
    );
    t.o.on_screen(second, "Anna: when are we meeting?".into(), t.now);
    assert!(
        t.world()
            .stables
            .last()
            .unwrap()
            .contains("Anna: when are we meeting?")
    );
    assert!(t.events().contains(&RuntimeEvent::Recognizing(false)));
}

#[test]
fn screen_off_captures_nothing() {
    let mut t = T::new("Hello there my");
    t.read();
    t.world().element = 2;
    t.read();
    assert!(t.world().captures.is_empty());
    assert!(t.world().clipboard_reads.is_empty());
}

#[test]
fn clipboard_goes_into_the_request_unless_it_looks_like_a_secret() {
    let mut t = T::full(with_screen(), "Hello there my", Vec::new());
    t.read();
    let key = t.world().clipboard_reads[0].clone();
    assert_eq!(key.element, 1);
    t.o.on_clipboard(
        key.clone(),
        "sk-proj-abcdefghijklmnop",
        crate::ClipboardFlags::default(),
        t.now,
    );
    assert!(t.world().stables.iter().all(|s| !s.contains("sk-proj")));
    t.o.on_clipboard(
        key,
        "Room 4, Friday",
        crate::ClipboardFlags::default(),
        t.now,
    );
    assert!(t.world().stables.last().unwrap().contains("Room 4, Friday"));
}

fn sample(text: &str) -> Sample {
    Sample {
        app: "notepad.exe".into(),
        domain: None,
        scope: "notepad.exe".into(),
        text: text.into(),
        accepted: true,
    }
}

/// Settings with «Use the writing profile in Rewrite» set to `on`.
fn with_rewrite_profile(on: bool) -> Settings {
    let mut s = Settings::default();
    s.suggest.rewrite_profile = on;
    s
}

#[test]
fn the_writing_profile_reaches_rewrite_only_with_its_switch_and_the_suggestions_always() {
    use writepilot_core::rewrite::{Action, Tone};
    for on in [false, true] {
        for action in [Action::Improve, Action::Shorter, Action::Longer, Action::Tone(Tone::Kind), Action::Custom("make it warmer".into())] {
            let mut t = T::full(with_rewrite_profile(on), "Hello there my",
                vec![sample("Zanzibar quarterly report went out to the whole team yesterday evening")]);
            t.read();
            assert!(t.world().stables.last().unwrap().contains("Zanzibar"), "the suggestions get the profile, switch {on}");
            start_rewrite_with(&mut t, "fix me please now", action.clone());
            let (_, request) = rewrites(&t).last().unwrap().clone();
            assert_eq!(request.contains("Zanzibar"), on, "{action:?}, switch {on}: {request}");
            assert_eq!(request.contains("<writing_profile>"), on, "{action:?}, switch {on}: {request}");
            assert!(request.contains("<text>\nfix me please now\n</text>"), "{request}");
        }
    }
}

#[test]
fn switching_the_rewrite_profile_on_asks_an_open_rewrite_again_with_the_profile() {
    let mut t = T::full(with_rewrite_profile(false), "Hello there my",
        vec![sample("Zanzibar quarterly report went out to the whole team yesterday evening")]);
    t.read();
    let rewrite = start_rewrite(&mut t, "fix me please now");
    assert!(!rewrites(&t)[0].1.contains("Zanzibar"), "Improve without the switch has no profile");
    t.o.apply(with_rewrite_profile(true), t.now);
    assert!(t.world().cancels.contains(&rewrite));
    let (again, data) = rewrites(&t).last().unwrap().clone();
    assert_ne!(again, rewrite);
    assert!(data.contains("Zanzibar"), "{data}");
}

#[test]
fn deleting_saved_texts_empties_the_profile_and_cancels_requests_made_with_it() {
    let mut t = T::full(
        with_rewrite_profile(true),
        "Hello there my",
        vec![sample(
            "Zanzibar quarterly report went out to the whole team yesterday evening",
        )],
    );
    t.read();
    assert!(
        t.world().stables.last().unwrap().contains("Zanzibar"),
        "the stored text is in the profile"
    );
    let rewrite = start_rewrite_with(&mut t, "fix me please now", writepilot_core::rewrite::Action::Shorter);
    assert!(rewrites(&t)[0].1.contains("Zanzibar"));
    t.events();

    t.o.delete_saved(crate::Deletion::All, t.now).unwrap();
    assert!(t.world().store.samples.is_empty());
    assert!(
        t.world().cancels.contains(&rewrite),
        "the Rewrite asked with the profile is cancelled"
    );
    let (again, data) = rewrites(&t).last().unwrap().clone();
    assert_ne!(again, rewrite);
    assert!(!data.contains("Zanzibar"));
    assert!(t.events().iter().any(|e| matches!(e, RuntimeEvent::RewriteRestarted { .. })));
    assert_eq!(t.o.saved_counts().unwrap(), []);

    t.o.rewrite_cancel(t.now);
    t.world().has_selection = false;
    t.world().selected.clear();
    t.type_text(" friend");
    assert!(!t.world().stables.last().unwrap().contains("Zanzibar"));
}

#[test]
fn privacy_deletion_errors_do_not_keep_old_profiles_or_record_the_deleted_visit_again() {
    for (all, partial_failure) in [(false, false), (true, false), (true, true)] {
        let mut settings = with_rewrite_profile(true);
        settings.suggest.record = true;
        settings.suggest.record_unaccepted = true;
        let mut t = T::full(settings,
            "Current unsaved visit has enough words to be recorded after leaving this field",
            vec![sample("Zanzibar quarterly report went out to the whole team yesterday evening")]);
        t.read();
        let rewrite = start_rewrite_with(&mut t, "fix me please now", writepilot_core::rewrite::Action::Shorter);
        assert!(rewrites(&t)[0].1.contains("Zanzibar"));
        {
            let mut w = t.world();
            w.store.texts_error = !partial_failure;
            w.store.delete_error_after_mutation = partial_failure;
        }
        let what = if all { crate::Deletion::All } else { crate::Deletion::Scope("notepad.exe".into()) };
        assert!(t.o.delete_saved(what, t.now).is_err());
        assert!(t.world().store.samples.is_empty());
        assert!(t.world().cancels.contains(&rewrite), "old Rewrite must be cancelled on an error too");
        let (again, data) = rewrites(&t).last().unwrap().clone();
        assert_ne!(again, rewrite);
        assert!(!data.contains("Zanzibar"), "no deleted excerpts in the retry");
        t.o.rewrite_cancel(t.now);
        {
            let mut w = t.world();
            w.store.texts_error = false;
            w.store.delete_error_after_mutation = false;
            w.has_selection = false;
            w.selected.clear();
        }
        t.type_text(" friend");
        assert!(!t.world().stables.last().unwrap().contains("Zanzibar"));
        {
            let mut w = t.world();
            w.element += 1;
            w.before = "Another short field".into();
        }
        t.read();
        assert!(t.world().store.samples.is_empty(), "the forgotten visit must not repopulate the store");
    }
}

#[test]
fn privacy_personalization_off_rebuilds_an_already_open_rewrite_without_deleting_texts() {
    let mut t = T::full(with_rewrite_profile(true), "Hello there my",
        vec![sample("Zanzibar quarterly report went out to the whole team yesterday evening")]);
    t.read();
    let rewrite = start_rewrite_with(&mut t, "fix me please now", writepilot_core::rewrite::Action::Shorter);
    assert!(rewrites(&t)[0].1.contains("Zanzibar"));
    let mut off = with_rewrite_profile(true);
    off.suggest.personalize = writepilot_core::personal::profile::Strength::Off;
    t.o.apply(off, t.now);
    assert!(t.world().cancels.contains(&rewrite));
    let (again, data) = rewrites(&t).last().unwrap().clone();
    assert_ne!(again, rewrite);
    assert!(!data.contains("Zanzibar"));
    assert_eq!(t.world().store.samples.len(), 1, "turning personalization off does not delete saved writing");
}

#[test]
fn deleting_one_app_keeps_the_others() {
    let mut other = sample("Mail written in the browser about the Zanzibar trip and the tickets");
    other.app = "chrome.exe".into();
    other.domain = Some("mail.example.com".into());
    other.scope = "mail.example.com".into();
    let mut t = T::full(
        Settings::default(),
        "Hello there my",
        vec![
            sample("Notes typed in notepad about groceries and the weekend plans"),
            other,
        ],
    );
    t.read();
    t.o.delete_saved(crate::Deletion::Scope("notepad.exe".into()), t.now)
        .unwrap();
    assert_eq!(
        t.o.saved_counts().unwrap(),
        [("mail.example.com".to_string(), 1)]
    );
}

fn on_demand_on_battery() -> Settings {
    Settings {
        suggest: writepilot_core::suggest::Settings {
            battery: writepilot_core::power::BatterySettings {
                on_demand_only: true,
                ..Default::default()
            },
            ..Default::default()
        },
        ..Settings::default()
    }
}

#[test]
fn on_battery_with_on_demand_only_suggestions_stop_and_come_back_on_mains() {
    let mut t = T::full(on_demand_on_battery(), "See you at the", Vec::new());
    t.read();
    let id = t.last_id();
    t.engine(done(id, " station"));
    assert_eq!(t.shown().as_deref(), Some(" station"));
    t.events();
    t.world().on_battery = true;
    t.wait(10);
    assert_eq!(t.shown(), None);
    let events = t.events();
    assert!(events.contains(&RuntimeEvent::Battery { on_battery: true }));
    assert!(events.contains(&RuntimeEvent::Silence(Some(crate::Silence::Battery))));

    let requests = t.world().suggests.len();
    t.world().on_battery = false;
    t.wait(5_000);
    assert_eq!(
        t.world().suggests.len(),
        requests,
        "power is polled every 10 s"
    );
    t.wait(5_001);
    assert!(
        t.events()
            .contains(&RuntimeEvent::Battery { on_battery: false })
    );
    assert_eq!(
        t.world().suggests.len(),
        requests + 1,
        "asked again on mains"
    );
}

#[test]
fn on_battery_without_battery_options_the_suggestion_stays() {
    let mut t = T::new("See you at the");
    t.read();
    let id = t.last_id();
    t.engine(done(id, " station"));
    t.world().on_battery = true;
    t.wait(10);
    assert!(
        t.events()
            .contains(&RuntimeEvent::Battery { on_battery: true })
    );
    assert_eq!(t.shown().as_deref(), Some(" station"));
}

/// Types a long text in field 1, then moves to field 2: how many texts the store got.
fn visit(record: bool, unaccepted: bool) -> usize {
    let settings = Settings {
        suggest: writepilot_core::suggest::Settings {
            record,
            record_unaccepted: unaccepted,
            ..Default::default()
        },
        ..Settings::default()
    };
    let mut t = T::full(settings, "", Vec::new());
    t.read();
    t.type_text("I am writing a long letter to my friend about the trip");
    {
        let mut w = t.world();
        w.element = 2;
        w.before.clear();
    }
    t.read();
    t.world().store.samples.len()
}

#[test]
fn recording_off_writes_nothing_to_the_store() {
    assert_eq!(visit(false, true), 0);
    assert_eq!(
        visit(true, true),
        1,
        "the same visit is recorded with recording on"
    );
    assert_eq!(
        visit(true, false),
        0,
        "only visits with an accepted suggestion by default"
    );
}

#[test]
fn an_accepted_suggestion_is_counted_and_its_visit_recorded() {
    let settings = Settings {
        suggest: writepilot_core::suggest::Settings {
            record: true,
            ..Default::default()
        },
        utc_offset_min: 240,
        ..Settings::default()
    };
    let mut t = T::full(settings, "I will send you the final report and", Vec::new());
    t.read();
    let id = t.last_id();
    t.engine(done(id, " the slides tomorrow"));
    t.now += 40;
    assert!(matches!(
        t.press(SCAN_TAB, NO_MODS),
        Decision::Swallow(Some(Command::AcceptWord { .. }))
    ));
    t.read();
    let day = Day::local(NOON, 240);
    assert_eq!(
        t.o.statistics(day, day).unwrap().total,
        Count {
            completed: 1,
            rewritten: 0
        }
    );
    assert!(
        t.world().store.samples.is_empty(),
        "recorded when the visit ends"
    );
    t.o.stop();
    let w = t.world();
    assert_eq!(w.store.samples.len(), 1);
    assert!(w.store.samples[0].0.accepted);
    assert_eq!(w.store.samples[0].1, NOON / 1000);
}

#[test]
fn typos_are_checked_once_the_dictionaries_are_set() {
    let mut t = T::new("I will see you tomorow");
    t.read();
    assert_eq!(t.world().fix, None, "no dictionaries yet");
    t.o.set_speller(std::sync::Arc::new(
        writepilot_core::typo::Speller::builtin(),
    ));
    t.type_text(" ");
    let fix = t.world().fix.clone();
    assert!(
        fix.as_ref().is_some_and(|(_, f)| f.contains("tomorrow")),
        "{fix:?}"
    );
}

// --- Rewrite window keys and cloud Rewrite ---

const SCAN_ENTER: u16 = 0x1C;
const SCAN_ESC: u16 = 0x01;

#[test]
fn enter_in_the_open_rewrite_window_replaces_and_gives_the_keys_back() {
    let mut t = T::new("Note: ");
    t.read();
    let id = start_rewrite(&mut t, "fix me please now");
    assert!(
        t.world().gate.snapshot().rewrite_open,
        "the hook knows the window is open"
    );
    // Enter while the variant is coming: swallowed, replaces once complete
    assert!(matches!(
        t.press(SCAN_ENTER, NO_MODS),
        Decision::Swallow(Some(Command::RewriteAccept { .. }))
    ));
    assert!(t.world().replaced.is_empty());
    t.engine(done(id, "Please fix me now."));
    assert_eq!(t.world().replaced, ["Please fix me now."]);
    assert!(!t.world().gate.snapshot().rewrite_open);
    assert!(
        t.world().to_app.is_empty(),
        "the swallowed Enter never reached the app"
    );
    assert_eq!(
        t.press(SCAN_ENTER, NO_MODS),
        Decision::Pass,
        "Enter is the app's again"
    );
}

/// Tab and Shift+Tab reach the window as its own keys and replace nothing; the digits carry their
/// action (1 translates Russian into English); Esc reaches the window too, which goes back or closes the session itself
/// (its «Close»): the loop does not decide.
#[test]
fn tab_digits_and_esc_over_options_reach_the_open_rewrite_window() {
    use writepilot_core::rewrite::{Action, TranslationLanguage};
    use writepilot_core::rewrite_view::WindowKey;
    let keys = |t: &T| t.events().iter().filter_map(|e| match e { RuntimeEvent::RewriteKey(k) => Some(k.clone()), _ => None }).collect::<Vec<_>>();
    let mut t = T::new("Note: ");
    t.read();
    let id = start_rewrite(&mut t, "исправь меня пожалуйста");
    t.engine(done(id, "Исправь меня, пожалуйста."));
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::RewriteKey { .. }))));
    assert!(matches!(t.press(SCAN_TAB, Mods { shift: true, ..NO_MODS }), Decision::Swallow(Some(Command::RewriteKey { .. }))));
    assert!(t.world().replaced.is_empty(), "Tab no longer replaces");
    for scan in [0x02, 0x03, 0x04] { t.press(scan, NO_MODS); }
    assert_eq!(keys(&t), [WindowKey::Next, WindowKey::Previous, WindowKey::Run(Action::Translate(TranslationLanguage::English)),
        WindowKey::Run(Action::Improve), WindowKey::Run(Action::Fix)]);
    assert!(t.world().to_app.is_empty(), "none of the window's keys reached the app");
    let session = t.o.rewrite.as_ref().map(|s| s.id).unwrap();
    assert!(matches!(t.press(SCAN_ESC, NO_MODS), Decision::Swallow(Some(Command::RewriteCancel { .. }))));
    let events = t.events();
    assert!(events.contains(&RuntimeEvent::RewriteKey(WindowKey::Escape)), "{events:?}");
    assert!(!events.contains(&RuntimeEvent::RewriteCancelled) && t.o.rewrite.is_some(), "the window decides");
    // the window showed its actions: it closes the session as its «Close» does
    t.o.rewrite_cancel_for(session, t.now);
    assert!(t.events().contains(&RuntimeEvent::RewriteCancelled));
    assert_eq!(t.press(0x02, NO_MODS), Decision::Pass, "with the window closed 1 types");
}

/// The user goes on typing in the source field after `Ctrl+D` («встреча в 12»), with its
/// window in front. The letter reaches the field, and so do the digits and `Tab` after it, also once the loop read the
/// field again: none of them starts an action or steps the window. `Enter` stays the window's.
#[test]
fn digits_and_tab_typed_on_in_the_source_field_reach_the_app_not_the_rewrite_window() {
    let source = writepilot_core::keys::RewriteSource { foreground: 1, pid: 7 };
    let mut t = T::new("Note: ");
    t.read();
    let id = start_rewrite(&mut t, "fix me please now");
    t.engine(done(id, "Please fix me now."));
    t.events();
    t.world().front = Some(source);
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    t.world().before.push('a');
    t.now += 30;
    t.read();
    for scan in [0x02, 0x03, SCAN_TAB] {
        t.world().front = Some(source);
        assert_eq!(t.press(scan, NO_MODS), Decision::Pass, "key {scan:#x} is the field's");
    }
    assert!(!t.events().iter().any(|e| matches!(e, RuntimeEvent::RewriteKey(_))), "no action started, no step");
    t.world().front = Some(source);
    assert!(matches!(t.press(SCAN_ENTER, NO_MODS), Decision::Swallow(Some(Command::RewriteAccept { .. }))));
    // the window hears of the `Enter` before the outcome of the replacement: a step waiting to act is dropped
    let events = t.events();
    let accept = events.iter().position(|e| *e == RuntimeEvent::RewriteKey(writepilot_core::rewrite_view::WindowKey::Accept));
    let outcome = events.iter().position(|e| matches!(e, RuntimeEvent::RewriteRefused { .. } | RuntimeEvent::RewriteReplaced { .. }));
    assert!(accept.is_some() && outcome.is_some() && accept < outcome, "{events:?}");
}

#[test]
fn esc_in_the_open_rewrite_window_closes_it_and_leaves_the_text() {
    let mut t = T::new("Note: ");
    t.read();
    let id = start_rewrite(&mut t, "fix me please now");
    t.engine(done(id, "Please fix me now."));
    assert!(matches!(
        esc_closes(&mut t),
        Decision::Swallow(Some(Command::RewriteCancel { .. }))
    ));
    assert!(!t.world().gate.snapshot().rewrite_open);
    assert!(
        t.events().contains(&RuntimeEvent::RewriteCancelled),
        "the window hears of the Esc it never saw"
    );
    t.o.rewrite_accept(t.now);
    assert!(t.world().replaced.is_empty(), "the source text stays");
    assert!(t.world().to_app.is_empty());
    assert_eq!(t.world().selected, "fix me please now", "the user's selection stays");
    // nothing open: a second cancel tells nothing
    t.o.rewrite_cancel(t.now);
    assert!(!t.events().contains(&RuntimeEvent::RewriteCancelled));
}

#[test]
fn esc_and_window_close_restore_the_caret_before_releasing_enter() {
    for esc in [true, false] {
        let mut t = T::new("Note: ");
        t.world().rewrite_original_caret = Some(9);
        open_rewrite(&mut t, "a🙂b");
        let session = t.o.rewrite.as_ref().unwrap().id;
        if esc {
            assert!(matches!(
                esc_closes(&mut t),
                Decision::Swallow(Some(Command::RewriteCancel { .. }))
            ));
        } else {
            t.o.rewrite_cancel_for(session, t.now);
        }
        assert_eq!(t.world().before, "Note: a🙂");
        assert_eq!(t.world().after, "b");
        assert_eq!(t.world().selected, "");
        assert!(t.events().contains(&RuntimeEvent::RewriteCancelled));
        assert_eq!(t.press(SCAN_ENTER, NO_MODS), Decision::Pass);
    }
}

/// The window must close even when the loop no longer holds its session.
#[test]
fn closing_a_window_whose_session_the_loop_does_not_hold_still_closes_it() {
    let mut t = T::new("Note: ");
    t.read();
    t.events();
    t.o.rewrite_cancel_for(42, t.now);
    assert_eq!(t.events(), vec![RuntimeEvent::RewriteClosed { session_id: 42 }]);
    // a live session is cancelled as before
    open_rewrite(&mut t, "fix me please now");
    let session = t.o.rewrite.as_ref().unwrap().id;
    t.events();
    t.o.rewrite_cancel_for(session, t.now);
    let events = t.events();
    assert!(events.contains(&RuntimeEvent::RewriteCancelled));
    assert!(!events.iter().any(|e| matches!(e, RuntimeEvent::RewriteClosed { .. })));
}

#[test]
fn a_new_ctrl_d_that_cannot_capture_closes_the_window_of_the_dropped_session() {
    let mut t = T::new("Note: ");
    t.world().rewrite_original_caret = Some(6);
    open_rewrite(&mut t, "fix me please now");
    let first = t.o.rewrite.as_ref().unwrap().id;
    t.events();
    // the capture of the next Ctrl+D is refused (the editor's focus moved under the reading)
    t.world().focus = 11;
    t.press(SCAN_D, CTRL);
    let events = t.events();
    assert!(t.o.rewrite.is_none(), "the old session is dropped");
    let closed = events.iter().position(|e| *e == RuntimeEvent::RewriteClosed { session_id: first });
    let failed = events.iter().position(|e| matches!(e, RuntimeEvent::RewriteFailed { .. }));
    assert!(closed.is_some(), "the window of the dropped session is told to close: {events:?}");
    assert!(failed.is_none_or(|f| closed.unwrap() < f), "the close comes before the failure");
    // a new Ctrl+D that starts replaces the window in place: no close for the old session
    t.world().focus = 10;
    open_rewrite(&mut t, "fix me please now");
    let second = t.o.rewrite.as_ref().unwrap().id;
    t.events();
    open_rewrite(&mut t, "another selection here");
    let events = t.events();
    assert!(!events.contains(&RuntimeEvent::RewriteClosed { session_id: second }), "{events:?}");
    assert!(events.iter().any(|e| matches!(e, RuntimeEvent::RewriteStarted { .. })));
}

#[test]
fn stopping_the_loop_closes_the_window_of_the_open_session() {
    let mut t = T::new("Note: ");
    open_rewrite(&mut t, "fix me please now");
    let session = t.o.rewrite.as_ref().unwrap().id;
    t.events();
    t.o.stop();
    assert!(t.events().contains(&RuntimeEvent::RewriteClosed { session_id: session }));
    // nothing open: stopping again tells nothing
    t.o.stop();
    assert!(!t.events().iter().any(|e| matches!(e, RuntimeEvent::RewriteClosed { .. })));
}

/// Leaving the window (focus back to the editor) keeps the variant: Enter in the editor still accepts it.
#[test]
fn leaving_the_rewrite_window_does_not_cancel_and_enter_still_accepts() {
    let mut t = T::new("Note: ");
    t.read();
    let id = start_rewrite(&mut t, "fix me please now");
    let session = t.o.rewrite.as_ref().unwrap().id;
    t.engine(done(id, "Please fix me now."));
    t.o.rewrite_window_focus_for(session, true);
    t.events();
    t.o.rewrite_window_focus_for(session, false);
    let events = t.events();
    assert!(!events.contains(&RuntimeEvent::RewriteCancelled), "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, RuntimeEvent::RewriteClosed { .. })));
    assert_eq!(t.o.rewrite.as_ref().map(|s| s.id), Some(session));
    assert!(matches!(
        t.press(SCAN_ENTER, NO_MODS),
        Decision::Swallow(Some(Command::RewriteAccept { .. }))
    ));
    assert_eq!(t.world().replaced, ["Please fix me now."]);
}

#[test]
fn enter_accepts_and_a_refusal_keeps_the_variant_and_the_keys_of_the_window() {
    let mut t = T::new("Note: ");
    t.read();
    let id = start_rewrite(&mut t, "fix me please now");
    t.engine(done(id, "Please fix me now."));
    t.world().after.push_str(" typed meanwhile");
    t.events();
    assert!(matches!(
        t.press(SCAN_ENTER, NO_MODS),
        Decision::Swallow(Some(Command::RewriteAccept { .. }))
    ));
    assert!(t.world().replaced.is_empty());
    assert!(t.events().iter().any(
        |e| matches!(e, RuntimeEvent::RewriteRefused { variant, .. } if variant == "Please fix me now.")
    ));
    assert!(t.world().gate.snapshot().rewrite_open, "the window is still open");
    assert!(matches!(
        esc_closes(&mut t),
        Decision::Swallow(Some(Command::RewriteCancel { .. }))
    ));
    assert!(t.events().contains(&RuntimeEvent::RewriteCancelled));
    assert!(t.world().to_app.is_empty());
    assert_eq!(t.press(SCAN_ESC, NO_MODS), Decision::Pass, "closed: the keys are the app's again");
}

/// A reported case: «Попробовал Ctrl+D, замена на другой текст, не произошла, по нажатию Enter я отправил
/// сообщение, хотя поп-ап был открыт». The replacement is refused (the field could not be read), the window stays with
/// the variant, and the next Enter — pressed or held — still does not reach the application.
/// The open Rewrite keeps `Enter` in the window it was started in even when the snapshot lost the
/// mark — a key that reached the application since (typing after a click) or a snapshot without it (the logic read
/// the Rewrite window's own page after a click on it). Without the mark, Enter used to reach Edge in both cases.
#[test]
fn the_open_rewrite_keeps_enter_in_its_window_when_the_snapshot_lost_the_mark() {
    let source = writepilot_core::keys::RewriteSource { foreground: 1, pid: 7 };
    let mut t = T::new("Note: ");
    t.read();
    let id = start_rewrite(&mut t, "fix me please now");
    assert_eq!(t.world().rewrite_sources, vec![Some(source)], "the loop gives the hook the source at once");
    t.engine(done(id, "Please fix me now."));
    t.events();
    t.world().front = Some(source);
    // the focus event empties the snapshot and the next reading is late
    t.world().gate.publish(KeySnapshot::default());
    t.now += 5_000;
    assert!(matches!(t.press(SCAN_ENTER, NO_MODS), Decision::Swallow(Some(Command::RewriteAccept { .. }))));
    assert!(t.events().iter().any(|e| matches!(e, RuntimeEvent::RewriteReplaced { .. })));
    assert!(t.world().to_app.is_empty(), "no Enter reached the application");
    assert_eq!(t.world().rewrite_sources.last(), Some(&None), "the session ended: the hook lets Enter go");
    assert!(matches!(t.press(SCAN_ENTER, NO_MODS), Decision::Pass));
}

/// The instruction field of the window has the focus: its `Enter` sends the instruction, the hook leaves it alone;
/// back in the application the source is set again. Esc ends the session and clears it.
#[test]
fn the_rewrite_source_follows_the_instruction_field_and_ends_with_the_session() {
    let source = writepilot_core::keys::RewriteSource { foreground: 1, pid: 7 };
    let mut t = T::new("Note: ");
    t.read();
    let id = start_rewrite(&mut t, "fix me please now");
    t.engine(done(id, "Please fix me now."));
    t.o.rewrite_window_focus(true);
    assert_eq!(t.world().rewrite_sources, vec![Some(source), None]);
    t.o.rewrite_window_focus(false);
    assert_eq!(t.world().rewrite_sources, vec![Some(source), None, Some(source)]);
    t.world().front = Some(source);
    t.world().gate.publish(KeySnapshot::default());
    assert!(matches!(esc_closes(&mut t), Decision::Swallow(Some(Command::RewriteCancel { .. }))));
    assert_eq!(t.world().rewrite_sources.last(), Some(&None));
    assert!(t.world().replaced.is_empty());
}

#[test]
fn enter_after_a_refused_replacement_does_not_reach_the_app_while_the_window_is_open() {
    let mut t = T::new("Note: ");
    t.read();
    let id = start_rewrite(&mut t, "fix me please now");
    t.engine(done(id, "Please fix me now."));
    t.world().replace_refusal = Some(Refusal::FieldUnavailable("UI Automation did not return one selection range".into()));
    t.events();
    assert!(matches!(
        t.press(SCAN_ENTER, NO_MODS),
        Decision::Swallow(Some(Command::RewriteAccept { .. }))
    ));
    assert!(t.events().iter().any(|e| matches!(
        e,
        RuntimeEvent::RewriteRefused { kind: crate::RewriteRefusal::FieldUnavailable, variant, .. } if variant == "Please fix me now."
    )));
    // the field is read again while the window shows the refusal
    t.now += 100;
    t.read();
    assert!(t.world().gate.snapshot().rewrite_open);
    // a second Enter: swallowed, and it does not try to replace again
    t.world().replace_refusal = None;
    t.now += 400;
    t.read();
    assert!(matches!(
        t.press(SCAN_ENTER, NO_MODS),
        Decision::Swallow(Some(Command::RewriteAccept { .. }))
    ));
    assert!(t.world().replaced.is_empty(), "a refused Rewrite does not retry on Enter");
    assert!(!t.events().iter().any(|e| matches!(e, RuntimeEvent::RewriteRefused { .. } | RuntimeEvent::RewriteReplaced { .. })));
    // held Enter: the press and every repeat are swallowed, the release too
    t.now += 400;
    t.read();
    let enter = KeyEvent { scan: SCAN_ENTER, down: true, mods: NO_MODS, numpad: None, own: false };
    let first = t.world().gate.decide(enter, t.now);
    assert!(matches!(first, Decision::Swallow(Some(Command::RewriteAccept { .. }))));
    for i in 1..=20 {
        assert!(
            matches!(t.world().gate.decide(enter, t.now + 500 + 33 * i), Decision::Swallow(None)),
            "repeat {i} swallowed"
        );
    }
    assert!(matches!(
        t.world().gate.decide(KeyEvent { down: false, ..enter }, t.now + 1200),
        Decision::Swallow(None)
    ));
    assert!(t.world().to_app.is_empty(), "no Enter reached the application");
    assert!(t.world().gate.snapshot().rewrite_open);
}

#[test]
fn stale_rewrite_window_focus_cannot_release_the_next_captures_enter_tab_or_esc() {
    let mut t = T::new("Note: ");
    t.read();
    start_rewrite(&mut t, "first selection need fixing");
    let first = t.o.rewrite.as_ref().unwrap().id;
    t.o.rewrite_cancel(t.now);
    start_rewrite(&mut t, "second selection need fixing");
    let second = t.o.rewrite.as_ref().unwrap().id;
    assert!(t.world().gate.snapshot().rewrite_open);
    t.o.rewrite_window_focus_for(first, true);
    assert!(t.world().gate.snapshot().rewrite_open, "old focus must not release source Enter/Tab/Esc");
    t.o.rewrite_window_focus_for(second, true);
    assert!(!t.world().gate.snapshot().rewrite_open);
    t.o.rewrite_window_focus_for(first, false);
    assert!(!t.world().gate.snapshot().rewrite_open);
    t.o.rewrite_window_focus_for(second, false);
    assert!(t.world().gate.snapshot().rewrite_open);
}

#[test]
fn typing_an_instruction_in_the_window_leaves_enter_to_the_window() {
    let mut t = T::new("Note: ");
    t.read();
    start_rewrite(&mut t, "fix me please now");
    t.o.rewrite_window_focus(true);
    assert!(!t.world().gate.snapshot().rewrite_open);
    assert_eq!(t.press(SCAN_ENTER, NO_MODS), Decision::Pass);
    // the key went on: the hook gets a new snapshot once the field is read after it
    t.read();
    t.o.rewrite_window_focus(false);
    assert!(t.world().gate.snapshot().rewrite_open);
}

#[test]
fn a_failed_variant_keeps_the_keys_of_the_open_window() {
    let mut t = T::new("Note: ");
    t.read();
    let id = start_rewrite(&mut t, "fix me please now");
    t.engine(Event::Finished {
        id,
        outcome: Outcome::Error("worker stopped".into()),
    });
    assert!(t.world().gate.snapshot().rewrite_open, "the window shows the error and is still open");
    assert!(matches!(
        t.press(SCAN_ENTER, NO_MODS),
        Decision::Swallow(Some(Command::RewriteAccept { .. }))
    ));
    assert!(t.world().replaced.is_empty() && t.world().to_app.is_empty());
    assert!(matches!(
        esc_closes(&mut t),
        Decision::Swallow(Some(Command::RewriteCancel { .. }))
    ));
    assert_eq!(t.press(SCAN_ENTER, NO_MODS), Decision::Pass);
}

fn cloud_settings(chosen: bool) -> Settings {
    let mut cloud = crate::CloudSettings::default();
    if chosen {
        cloud.choose_cloud(
            writepilot_core::cloud::Provider::OpenAi,
            "",
            "test-model",
            "/home/user/.secrets/openai/key".into(),
        );
    }
    Settings {
        cloud,
        ..Settings::default()
    }
}

#[test]
fn a_rewrite_reply_in_a_json_loop_is_cleaned_and_stopped_at_its_second_variant() {
    // a real reply of Gemma 3 1B: the object it was given, repeated without an end
    let mut t = T::new("Note: ");
    t.read();
    let id = start_rewrite(&mut t, "this sentence need fixing");
    let text = &rewrites(&t)[0].1;
    assert!(
        text.contains("<text>\nthis sentence need fixing\n</text>")
            && !text.contains("source_text"),
        "{text}"
    );
    // the local bound follows the text: 25 characters, 9 tokens by the estimate, twice that and 64
    assert_eq!(t.world().rewrite_limits, [2 * 9 + 64]);
    for piece in [
        "{\"",
        "source",
        "_text",
        "\":\"",
        "This sentence",
        " needs fixing.",
        "\",\"",
        "source_text",
        "\":\"",
        "Another",
    ] {
        t.engine(token(id, piece));
    }
    let events = t.events();
    let tokens: String = events
        .iter()
        .filter_map(|e| match e {
            RuntimeEvent::RewriteToken { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        tokens, "This sentence needs fixing.",
        "only the first variant, without the object"
    );
    assert!(events.contains(&RuntimeEvent::RewriteDone {
        text: "This sentence needs fixing.".into()
    }));
    assert_eq!(
        t.world().cancels,
        [id],
        "the engine is stopped at the second variant"
    );
    // its ending after the cancel belongs to no running request
    t.engine(Event::Finished {
        id,
        outcome: Outcome::Cancelled,
    });
    assert!(
        !t.events()
            .iter()
            .any(|e| matches!(e, RuntimeEvent::RewriteFailed { .. }))
    );
    t.o.rewrite_accept(t.now);
    assert_eq!(t.world().replaced, ["This sentence needs fixing."]);
}

#[test]
fn a_cloud_reply_with_an_introduction_is_cleaned_and_keeps_its_bound() {
    let mut t = T::full(cloud_settings(true), "Note: ", Vec::new());
    t.read();
    select(&mut t, "fix me please now");
    t.press(SCAN_D, CTRL);
    t.o.rewrite_action(writepilot_core::rewrite::Action::Improve, t.now);
    let (id, _) = t.world().cloud[0].clone();
    t.o.on_cloud(
        id,
        crate::CloudReply::Part("Here is the rewritten text:\n\"".into()),
        t.now,
    );
    t.o.on_cloud(
        id,
        crate::CloudReply::Part("Please fix me now.\"".into()),
        t.now,
    );
    t.o.on_cloud(
        id,
        crate::CloudReply::Done("Here is the rewritten text:\n\"Please fix me now.\"".into()),
        t.now,
    );
    assert!(t.events().contains(&RuntimeEvent::RewriteDone {
        text: "Please fix me now.".into()
    }));
    t.o.rewrite_accept(t.now);
    assert_eq!(t.world().replaced, ["Please fix me now."]);
    assert!(
        t.world().rewrite_limits.is_empty(),
        "the local engine got nothing"
    );
}

#[test]
fn with_consent_rewrite_goes_to_the_cloud_and_suggestions_stay_local() {
    let mut t = T::full(cloud_settings(true), "Note: ", Vec::new());
    t.read();
    select(&mut t, "fix me please now");
    assert!(matches!(
        t.press(SCAN_D, CTRL),
        Decision::Swallow(Some(Command::Rewrite))
    ));
    assert!(t.world().cloud.is_empty(), "opening the window asks nothing of the cloud either");
    t.o.rewrite_action(writepilot_core::rewrite::Action::Improve, t.now);
    assert!(rewrites(&t).is_empty(), "the local engine gets no Rewrite");
    let (id, data) = t.world().cloud[0].clone();
    assert!(data.contains("fix me please now"));
    t.o.on_cloud(id, crate::CloudReply::Part("Please ".into()), t.now);
    t.o.on_cloud(
        id,
        crate::CloudReply::Done("Please fix me now.".into()),
        t.now,
    );
    assert!(t.events().contains(&RuntimeEvent::RewriteToken {
        text: "Please".into()
    }));
    t.o.rewrite_accept(t.now);
    assert_eq!(t.world().replaced, ["Please fix me now."]);

    t.world().has_selection = false;
    t.world().selected.clear();
    t.type_text(" and then");
    assert!(
        !t.world().suggests.is_empty(),
        "suggestions go to the local engine"
    );
    assert_eq!(t.world().cloud.len(), 1, "never to the cloud");
}

#[test]
fn a_new_action_cancels_the_cloud_request_and_its_late_replies_are_dropped() {
    let mut t = T::full(cloud_settings(true), "Note: ", Vec::new());
    t.read();
    select(&mut t, "fix me please now");
    t.press(SCAN_D, CTRL);
    t.o.rewrite_action(writepilot_core::rewrite::Action::Improve, t.now);
    let first = t.world().cloud[0].0;
    t.o.rewrite_action(writepilot_core::rewrite::Action::Shorter, t.now);
    assert_eq!(t.world().cloud_cancels, [first]);
    let second = t.world().cloud[1].0;
    t.o.on_cloud(first, crate::CloudReply::Done("stale".into()), t.now);
    t.o.on_cloud(second, crate::CloudReply::Done("Fix it.".into()), t.now);
    t.o.rewrite_accept(t.now);
    assert_eq!(t.world().replaced, ["Fix it."]);
}

#[test]
fn shutdown_cancels_cloud_rewrite_and_ignores_its_late_stream() {
    let mut t = T::full(cloud_settings(true), "Note: ", Vec::new());
    t.read();
    open_rewrite(&mut t, "fix me please now");
    t.o.rewrite_action(writepilot_core::rewrite::Action::Improve, t.now);
    let id = t.world().cloud[0].0;
    t.events();

    t.o.stop();
    assert_eq!(t.world().cloud_cancels, [id], "shutdown cancels the active transport request");
    assert!(t.o.rewrite.is_none());
    t.o.on_cloud(id, crate::CloudReply::Part("late ".into()), t.now);
    t.o.on_cloud(id, crate::CloudReply::Done("late replacement".into()), t.now);
    assert!(!t.events().iter().any(|event| matches!(event,
        RuntimeEvent::RewriteToken { .. } | RuntimeEvent::RewriteDone { .. } | RuntimeEvent::RewriteReplaced { .. })));
    assert!(t.world().replaced.is_empty());
    t.o.stop();
    assert_eq!(t.world().cloud_cancels, [id], "a second stop cannot cancel the same request twice");
}

#[test]
fn shutdown_cancels_local_requests_and_finishes_the_recording_visit_once() {
    let source = "I will send you the final report tomorrow";
    let mut settings = Settings::default();
    settings.suggest.record = true;
    settings.suggest.record_unaccepted = true;
    let mut t = T::full(settings, source, Vec::new());
    t.read();
    let id = t.last_id();
    assert!(t.o.engine_busy());
    t.o.stop();
    assert_eq!(t.world().cancels, [id]);
    assert!(!t.o.engine_busy());
    assert_eq!(t.world().store.samples.len(), 1);
    assert_eq!(t.world().store.samples[0].0.text, source);
    t.events();
    t.o.on_engine(word(id, " stale"), t.now);
    assert!(t.shown().is_none());
    assert!(!t.events().iter().any(|event| matches!(event, RuntimeEvent::SuggestionShown { .. })));
    t.o.stop();
    assert_eq!(t.world().store.samples.len(), 1);
    assert_eq!(t.world().cancels, [id]);

    let mut rewrite = T::new("Note: ");
    rewrite.read();
    let id = start_rewrite(&mut rewrite, "fix me please now");
    let already_cancelled = rewrite.world().cancels.len();
    rewrite.o.stop();
    assert_eq!(rewrite.world().cancels[already_cancelled..], [id], "local Rewrite is cancelled too");
    assert!(rewrite.o.rewrite.is_none());
}

#[test]
fn a_new_cloud_address_brings_rewrite_back_to_the_local_model() {
    let mut settings = cloud_settings(true);
    let mut t = T::full(settings.clone(), "Note: ", Vec::new());
    t.read();
    settings.cloud.set_base_url("https://proxy.example.com/v1");
    t.o.apply(settings, t.now);
    let id = start_rewrite(&mut t, "fix me please now");
    assert!(
        t.world().cloud.is_empty(),
        "nothing goes to the new address"
    );
    t.engine(done(id, "Local."));
    t.o.rewrite_accept(t.now);
    assert_eq!(t.world().replaced, ["Local."]);
}

#[test]
fn without_consent_rewrite_stays_local() {
    let mut t = T::full(cloud_settings(false), "Note: ", Vec::new());
    t.read();
    let id = start_rewrite(&mut t, "fix me please now");
    assert!(t.world().cloud.is_empty());
    t.engine(done(id, "Local."));
    t.o.rewrite_accept(t.now);
    assert_eq!(t.world().replaced, ["Local."]);
}

// --- focus changes, nowhere to draw, Tab delivery and the app icon ---

#[test]
fn the_rewrite_closes_when_the_focus_goes_to_another_application() {
    let mut t = T::new("Note: ");
    t.read();
    let id = start_rewrite(&mut t, "fix me please now");
    t.engine(done(id, "Please fix me now."));
    assert!(t.world().gate.snapshot().rewrite_open);
    let _ = t.events();
    // a click into another application; the reader reports its field
    {
        let mut w = t.world();
        w.app = "slack.exe".into();
        w.element = 2;
        w.focus = 20;
        w.before = "ok".into();
        w.selected.clear();
        w.has_selection = false;
    }
    t.now += 40;
    t.read();
    assert!(
        t.events().contains(&RuntimeEvent::RewriteCancelled),
        "the window is told to close"
    );
    assert!(!t.world().gate.snapshot().rewrite_open);
    assert_eq!(
        t.press(SCAN_ENTER, NO_MODS),
        Decision::Pass,
        "Enter is the other application's"
    );
    assert_eq!(t.world().to_app, [SCAN_ENTER]);
    t.o.rewrite_accept(t.now);
    assert!(t.world().replaced.is_empty(), "nothing is left to accept");
}

#[test]
fn the_field_is_re_read_while_the_rewrite_window_is_open_and_an_unconfirmed_enter_passes() {
    let mut t = T::new("Note: ");
    t.read();
    let id = start_rewrite(&mut t, "fix me please now");
    t.engine(done(id, "Please fix me now."));
    assert_eq!(t.shown(), None, "no suggestion is visible: only the Rewrite keeps the reader going");
    let reads = t.world().read_requests;
    t.wait(10);
    t.wait(super::RECHECK_MS);
    assert_eq!(t.world().read_requests, reads + 2);
    // the readings keep the window's keys alive ...
    t.read();
    t.now += writepilot_core::keys::STALE_MS - 1;
    assert!(matches!(
        t.press(SCAN_ESC, NO_MODS),
        Decision::Swallow(Some(Command::RewriteCancel { .. }))
    ));
    // ... and without them Enter is the application's
    let mut t = T::new("Note: ");
    t.read();
    let id = start_rewrite(&mut t, "fix me please now");
    t.engine(done(id, "Please fix me now."));
    t.now += writepilot_core::keys::STALE_MS;
    assert_eq!(t.press(SCAN_ENTER, NO_MODS), Decision::Pass);
    assert!(t.world().replaced.is_empty());
}

#[test]
fn a_suggestion_with_nowhere_to_draw_is_not_offered_and_the_reason_is_reported() {
    let mut t = T::new("Thanks for the quick");
    t.world().no_geometry = true;
    t.read();
    let _ = t.events();
    t.engine(done(101, " reply, see you"));
    assert_eq!(t.shown(), None, "nothing can be drawn");
    assert!(t.world().shows.is_empty());
    assert_eq!(t.world().gate.snapshot().offered, None);
    let events = t.events();
    assert!(
        events.contains(&RuntimeEvent::Silence(Some(crate::Silence::CaretUnknown))),
        "{events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, RuntimeEvent::SuggestionShown { .. })),
        "nothing appeared"
    );
    assert_eq!(
        t.press(SCAN_TAB, NO_MODS),
        Decision::Pass,
        "Tab types no text the user never saw"
    );
    assert!(t.world().inserted.is_empty());
    // the field starts telling where its caret is: the same suggestion is drawn and offered
    t.world().no_geometry = false;
    t.now += 30;
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" reply, see you"));
    assert!(t.world().gate.snapshot().offered.is_some());
    assert!(t.events().contains(&RuntimeEvent::Silence(None)));
    assert!(matches!(
        t.press(SCAN_TAB, NO_MODS),
        Decision::Swallow(Some(Command::AcceptWord { .. }))
    ));
    assert_eq!(t.world().inserted, [" reply,"]);
    // and losing the geometry under a drawn suggestion takes it from the keys again
    t.world().no_geometry = true;
    t.now += 30;
    t.read();
    assert_eq!(t.shown(), None);
    assert_eq!(t.world().gate.snapshot().offered, None);
}

#[test]
fn a_fix_with_nowhere_to_draw_is_not_offered() {
    let mut t = T::new("I will see you tomorow");
    t.world().no_geometry = true;
    t.read();
    t.o.set_speller(std::sync::Arc::new(
        writepilot_core::typo::Speller::builtin(),
    ));
    t.type_text(" ");
    assert_eq!(t.world().fix, None);
    assert_eq!(t.world().gate.snapshot().swap, None);
    let wake = t.o.next_wake();
    let immediate_hides = t.world().at_once;
    t.o.on_hook(HookEvent::Scroll { at_ms: t.now }, t.now);
    assert_eq!(t.o.next_wake(), wake);
    assert_eq!(t.world().at_once, immediate_hides);
    assert_eq!(t.press(SCAN_TAB, NO_MODS), Decision::Pass);
    assert!(t.world().inserted.is_empty());
}

#[test]
fn tab_whose_text_did_not_go_into_the_same_field_reaches_the_application() {
    for error in [
        InputError::TargetCheckTimedOut,
        InputError::TargetCheckTimedOutWithDetails("uia".into()),
        InputError::TargetCheckUnavailable("uia".into()),
        InputError::InputRejected,
    ] {
        let mut t = T::new("Thanks for the quick");
        t.read();
        t.engine(done(101, " reply, see you"));
        t.world().insert_error = Some(error.clone());
        assert!(matches!(
            t.press(SCAN_TAB, NO_MODS),
            Decision::Swallow(Some(Command::AcceptWord { .. }))
        ));
        assert!(t.world().inserted.is_empty());
        assert_eq!(
            t.world().to_app,
            [SCAN_TAB],
            "{error:?}: the field is the same, Tab does what it does without a suggestion"
        );
        assert!(t.events().contains(&RuntimeEvent::InputFailed {
            action: InputAction::Insert,
            error
        }));
        assert_eq!(t.shown(), None, "the suggestion is dropped");
    }
}

#[test]
fn tab_is_not_repeated_when_the_target_changed_or_the_hook_is_down() {
    for error in [
        InputError::TargetChanged("focus"),
        InputError::TargetChangedWithDetails("pid".into()),
        InputError::HookUnavailable,
        InputError::KeyboardDelayExpired,
    ] {
        let mut t = T::new("Thanks for the quick");
        t.read();
        t.engine(done(101, " reply, see you"));
        t.world().insert_error = Some(error.clone());
        assert!(matches!(
            t.press(SCAN_TAB, NO_MODS),
            Decision::Swallow(Some(Command::AcceptWord { .. }))
        ));
        assert!(
            t.world().to_app.is_empty(),
            "{error:?}: no Tab into a field that may be another one"
        );
        assert!(t.events().contains(&RuntimeEvent::InputFailed {
            action: InputAction::Insert,
            error
        }));
    }
}

fn click(alt: bool) -> IconClick {
    IconClick {
        button: IconButton::Left,
        shift: false,
        ctrl: false,
        alt,
    }
}

#[test]
fn the_icon_stands_at_a_field_with_suggestions_and_goes_where_writepilot_does_not_work() {
    let mut t = T::new("Hello");
    t.read();
    let field = Rect { x: 100, y: 190, w: 1900, h: 210 };
    assert_eq!(t.world().icon, Some((field, 144)));
    let changes = t.world().icon_changes;
    // typing in the same field does not move or redraw it
    t.type_text(" wor");
    let (icon, now_changes) = {
        let w = t.world();
        (w.icon, w.icon_changes)
    };
    assert_eq!((icon, now_changes), (Some((field, 144)), changes));
    // an application with higher rights: no access, no icon
    t.world().element = 2;
    t.world().access = RewriteAccess { elevated: true, ..RewriteAccess::default() };
    t.read();
    assert_eq!(t.world().icon, None);
    // a field that tells no rectangle: nowhere to put it
    t.world().element = 3;
    t.world().access = RewriteAccess::default();
    t.world().no_geometry = true;
    t.read();
    assert_eq!(t.world().icon, None);
}

/// The same field told 1–2 px apart keeps the
/// icon's place; the place is asked for again only when the field moved more or another field came.
#[test]
fn the_icon_keeps_its_place_while_the_field_jitters_by_one_or_two_pixels() {
    let mut t = T::new("Hello");
    t.read();
    let changes = t.world().icon_changes;
    for moved in [(1, 0), (0, -2), (2, 1), (0, 0)] {
        t.world().moved = moved;
        t.read();
    }
    assert_eq!(t.world().icon_changes, changes, "no new choice of place for a jitter");
    assert_eq!(t.world().icon, Some((Rect { x: 100, y: 190, w: 1900, h: 210 }, 144)));
    t.world().moved = (0, 3);
    t.read();
    assert_eq!(t.world().icon_changes, changes + 1);
    assert_eq!(t.world().icon, Some((Rect { x: 100, y: 193, w: 1900, h: 210 }, 144)));
    t.world().element = 2;
    t.read();
    assert_eq!(t.world().icon_changes, changes + 2, "another field: placed again");
}

#[test]
fn the_icon_setting_off_takes_the_icon_away_at_once_and_on_brings_it_back() {
    // the settings can hide the field icon
    let mut t = T::new("Hello");
    t.read();
    let field = Rect { x: 100, y: 190, w: 1900, h: 210 };
    assert_eq!(t.world().icon, Some((field, 144)));
    let mut settings = Settings::default();
    settings.suggest.show_field_icon = false;
    t.o.apply(settings.clone(), t.now);
    assert_eq!(t.world().icon, None);
    t.read();
    assert_eq!(t.world().icon, None, "no field gets it while the setting is off");
    settings.suggest.show_field_icon = true;
    t.o.apply(settings, t.now);
    assert_eq!(t.world().icon, Some((field, 144)));
}

#[test]
fn a_click_on_the_icon_asks_the_application_for_the_settings_of_this_app() {
    let mut t = T::new("Hello");
    t.read();
    t.events();
    t.world().clicks.push_back(IconClick { button: IconButton::Right, ..click(false) });
    t.o.pump_icon(t.now);
    assert_eq!(
        t.events(),
        vec![RuntimeEvent::IconClicked { app: "notepad.exe".into(), domain: None }]
    );
    assert!(t.world().to_app.is_empty(), "a plain click types nothing");
}

#[test]
fn an_alt_click_on_the_icon_types_a_plain_tab_once_alt_is_up() {
    let mut t = T::new("Hello");
    t.read();
    t.events();
    t.world().alt_held = true;
    t.world().clicks.push_back(click(true));
    t.o.pump_icon(t.now);
    // Ctrl between Alt down and up keeps the application out of its menu; no Tab while Alt is down (Alt+Tab)
    assert_eq!(t.world().to_app, vec![0x1D]);
    t.now += 200;
    t.o.pump_icon(t.now);
    assert_eq!(t.world().to_app, vec![0x1D]);
    t.world().alt_held = false;
    t.now += 50;
    t.o.pump_icon(t.now);
    assert_eq!(t.world().to_app, vec![0x1D, SCAN_TAB]);
    t.o.pump_icon(t.now + 10);
    assert_eq!(t.world().to_app, vec![0x1D, SCAN_TAB], "one Tab per click");
    assert!(!t.events().iter().any(|e| matches!(e, RuntimeEvent::IconClicked { .. })));
    // Alt held too long: the Tab is dropped rather than typed long after the click
    t.world().to_app.clear();
    t.world().alt_held = true;
    t.world().clicks.push_back(click(true));
    t.o.pump_icon(t.now);
    t.now += super::ALT_CLICK_WAIT_MS + 1;
    t.world().alt_held = false;
    t.o.pump_icon(t.now);
    assert_eq!(t.world().to_app, vec![0x1D]);
}

#[test]
fn the_advice_on_accessibility_goes_when_the_field_no_longer_needs_it() {
    let mut t = T::new("Hello");
    t.world().app = "code.exe".into();
    t.read();
    t.events();
    // VS Code says its editor is not accessible
    let mut r = reading_of(&mut t.world(), t.now);
    r.accessibility_setup_needed = true;
    t.o.on_reading(r, t.now);
    assert!(t.events().contains(&RuntimeEvent::AccessibilitySetup {
        app: "code.exe".into(),
        setup_needed: true,
        accessibility_off: false
    }));
    // the same field again: told once
    let mut r = reading_of(&mut t.world(), t.now);
    r.accessibility_setup_needed = true;
    t.o.on_reading(r, t.now);
    assert!(!t.events().iter().any(|e| matches!(e, RuntimeEvent::AccessibilitySetup { .. })));
    // Notepad has the focus now
    t.world().app = "notepad.exe".into();
    t.world().element = 9;
    t.read();
    assert!(t.events().contains(&RuntimeEvent::AccessibilitySetupGone));
    t.read();
    assert!(!t.events().contains(&RuntimeEvent::AccessibilitySetupGone), "told once");
}

#[test]
fn improve_compatibility_reaches_the_hook_and_the_reader_at_start_and_when_it_changes() {
    use writepilot_core::rules::{AppRule, RuleKey};
    let mut settings = Settings::default();
    let on = AppRule { improve_compatibility: true, ..AppRule::default() };
    settings.suggest.rules.set(RuleKey::App("legacyedit".into()), on.clone());
    settings.suggest.rules.set(RuleKey::App("winword".into()), AppRule::default());
    settings.suggest.rules.set(RuleKey::Site("mail.example.com".into()), on.clone());
    let mut t = T::full(settings.clone(), "", Vec::new());
    assert_eq!(t.world().compat_hook, vec![vec!["legacyedit.exe".to_string()]]);
    assert_eq!(t.world().compat_reader, vec![vec!["legacyedit.exe".to_string()]]);
    // another setting changes: the list is not sent again
    let mut same = settings.clone();
    same.suggest.trailing_space = !same.suggest.trailing_space;
    t.o.apply(same, t.now);
    assert_eq!(t.world().compat_hook.len(), 1);
    // turned on for Word, off for the editor
    let mut next = settings;
    next.suggest.rules.set(RuleKey::App("winword".into()), on);
    next.suggest.rules.set(RuleKey::App("legacyedit".into()), AppRule::default());
    t.o.apply(next, t.now);
    assert_eq!(t.world().compat_hook.last(), Some(&vec!["winword.exe".to_string()]));
    assert_eq!(t.world().compat_reader.last(), Some(&vec!["winword.exe".to_string()]));
}

// --- sources turned off during a rewrite ---

#[test]
fn sources_turned_off_leave_the_open_rewrite_and_its_next_cloud_request() {
    let mut settings = with_screen();
    settings.cloud = cloud_settings(true).cloud;
    let mut t = T::full(settings.clone(), "Note: ", Vec::new());
    t.read();
    let ticket = t.world().captures[0].0;
    t.o.on_screen(ticket, "Anna: the launch code is 4471".into(), t.now);
    let key = t.world().clipboard_reads[0].clone();
    t.o.on_clipboard(key, "Room 4, Friday", crate::ClipboardFlags::default(), t.now);
    select(&mut t, "fix me please now");
    assert!(matches!(t.press(SCAN_D, CTRL), Decision::Swallow(Some(Command::Rewrite))));
    t.o.rewrite_action(writepilot_core::rewrite::Action::Improve, t.now);
    let first = t.world().cloud.last().unwrap().1.clone();
    assert!(first.contains("launch code") && first.contains("Room 4"), "both sources are on: {first}");
    settings.sources = crate::ContextSettings { screen: false, clipboard: false };
    t.o.apply(settings, t.now);
    let restarted = t.world().cloud.last().unwrap().1.clone();
    assert!(!restarted.contains("launch code") && !restarted.contains("Room 4"), "the request under way is asked again without them: {restarted}");
    t.o.rewrite_action(writepilot_core::rewrite::Action::Shorter, t.now);
    let shorter = t.world().cloud.last().unwrap().1.clone();
    assert!(shorter.contains("fix me please now"));
    assert!(!shorter.contains("launch code") && !shorter.contains("Room 4"), "the next action carries neither: {shorter}");
}

// --- secrets of the clipboard and the screen ---

#[test]
fn no_secret_of_the_clipboard_or_the_screen_reaches_the_cloud_request() {
    // synthetic GitHub token of the gitleaks form, not a real key
    const TOKEN: &str = "ghp_Ht9fHS33pQhvU168IbgNu92mAysddAV4O9Qr";
    let mut settings = with_screen();
    settings.cloud = cloud_settings(true).cloud;
    let mut t = T::full(settings, "Note: ", Vec::new());
    t.read();
    let ticket = t.world().captures[0].0;
    t.o.on_screen(ticket, format!("Anna: the token is {TOKEN}\nAnna: see you at five"), t.now);
    let key = t.world().clipboard_reads[0].clone();
    t.o.on_clipboard(key, &format!("мой токен {TOKEN} для репо"), crate::ClipboardFlags::default(), t.now);
    select(&mut t, "fix me please now");
    assert!(matches!(t.press(SCAN_D, CTRL), Decision::Swallow(Some(Command::Rewrite))));
    for action in [writepilot_core::rewrite::Action::Improve, writepilot_core::rewrite::Action::Shorter] {
        t.o.rewrite_action(action, t.now);
        let data = t.world().cloud.last().unwrap().1.clone();
        assert!(data.contains("fix me please now"), "{data}");
        assert!(data.contains("see you at five"), "the rest of the screen goes: {data}");
        assert!(!data.contains("Ht9fHS33"), "no part of the token: {data}");
        assert!(!data.contains("для репо"), "the clipboard with a secret goes nowhere: {data}");
    }
    assert!(t.world().stables.iter().all(|s| !s.contains("Ht9fHS33")), "nor into the local requests");
}

#[test]
fn an_emoji_offer_without_a_suggestion_keeps_the_field_re_read() {
    let mut t = T::new("Это было так смешно");
    t.read();
    t.type_text(" :joy");
    assert!(t.world().list.is_some(), "the picker is drawn");
    assert_eq!(t.shown(), None, "no suggestion is visible");
    let before = t.world().read_requests;
    t.wait(RECHECK_MS);
    assert!(t.world().read_requests > before, "the loop asks for a re-read while the picker takes Tab");
    // the reading it asked for keeps Tab with the picker past the first snapshot's end
    t.read();
    t.wait(RECHECK_MS);
    t.read();
    t.now += 30;
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::ApplySwap { .. }))));
}

#[test]
fn a_late_reading_does_not_stretch_how_long_tab_is_taken() {
    let mut t = T::new("Thanks for the ");
    t.read();
    t.engine(done(101, "quick reply"));
    assert_eq!(t.shown().as_deref(), Some("quick reply"));
    // a reading taken at 1500 reaches the loop at 2000 (a slow field, a busy loop): it was stale at 1850
    t.now = 2_000;
    let late = reading_of(&mut t.world(), 1_500);
    t.o.on_reading(late, t.now);
    assert!(t.world().gate.snapshot().valid_until <= 1_850, "{}", t.world().gate.snapshot().valid_until);
    assert_eq!(t.press(SCAN_TAB, NO_MODS), Decision::Pass);
    assert!(t.world().inserted.is_empty());
}

#[test]
fn an_emoji_picker_with_nowhere_to_draw_is_not_offered() {
    let mut t = T::new("Это было так смешно");
    t.world().no_geometry = true;
    t.read();
    t.type_text(" :joy");
    assert_eq!(t.world().list, None);
    assert_eq!(t.world().gate.snapshot().swap, None);
    assert_eq!(t.press(SCAN_TAB, NO_MODS), Decision::Pass);
    assert_eq!(t.world().before, "Это было так смешно :joy", "nothing the user never saw is typed");
}

#[test]
fn ctrl_d_right_after_ctrl_a_captures_once_the_field_shows_the_selection() {
    // Edge applied Ctrl+A after Ctrl+D was taken, and the capture saw no selection
    for deadline in [false, true] {
        let mut t = T::new("");
        t.world().access = RewriteAccess { selection: true, restore_selection: true, replace: true, elevated: false };
        t.world().before = "pls send me the file asap thx".into();
        t.read();
        t.now += 30;
        assert_eq!(t.press(0x1E, CTRL), Decision::Pass, "Ctrl+A goes to the application");
        t.now += 5;
        assert!(matches!(t.press(SCAN_D, CTRL), Decision::Swallow(Some(Command::Rewrite))));
        assert!(rewrites(&t).is_empty(), "no capture before the field shows Ctrl+A");
        {
            let mut w = t.world();
            w.has_selection = true;
            w.selected = std::mem::take(&mut w.before);
        }
        if deadline {
            t.wait(300);
        } else {
            t.now += 20;
            t.read();
        }
        assert!(t.events().iter().any(|e| matches!(e, RuntimeEvent::RewriteStarted { .. })), "deadline {deadline}");
        assert!(rewrites(&t).is_empty(), "the window opened; nothing asked yet");
        t.o.rewrite_action(writepilot_core::rewrite::Action::Improve, t.now);
        let asked = rewrites(&t);
        assert_eq!(asked.len(), 1, "deadline {deadline}");
        assert!(asked[0].1.contains("pls send me the file asap thx"), "{}", asked[0].1);
    }
}

#[test]
fn window_move_hides_everything_and_the_next_reading_draws_it_where_the_field_is() {
    let mut t = T::new("Thanks for the quick");
    t.read();
    t.engine(word(101, " reply"));
    assert_eq!(t.shown().as_deref(), Some(" reply"));
    let caret = |t: &T| t.world().view.as_ref().map(|f| f.caret.unwrap());
    assert_eq!(caret(&t), Some(Rect { x: 260, y: 200, w: 1, h: 16 }));
    assert_eq!(t.world().icon, Some((Rect { x: 100, y: 190, w: 1900, h: 210 }, 144)));

    // the user drags the window: suggestion and icon go at once, Tab is the application's
    t.o.on_window_moving(t.now);
    assert_eq!(t.shown(), None);
    assert_eq!(t.world().at_once, 1, "without the fade-out");
    assert_eq!(t.world().icon, None);
    assert!(gate_leaves_tab_untaken(t.world().gate.decide(KeyEvent { scan: SCAN_TAB, down: true, mods: NO_MODS, numpad: None, own: false }, t.now)));
    // a re-read during the drag (same window and focus) draws nothing
    t.world().moved = (40, 60);
    t.now += 50;
    t.read();
    assert_eq!(t.shown(), None);
    assert_eq!(t.world().icon, None);

    // the move ends: the field is read again and the same suggestion stands at the new place
    let reads = t.world().read_requests;
    t.world().moved = (160, 120);
    t.o.on_window_moved(t.now);
    assert_eq!(t.world().read_requests, reads + 1);
    t.now += 30;
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" reply"));
    assert_eq!(caret(&t), Some(Rect { x: 420, y: 320, w: 1, h: 16 }));
    assert_eq!(t.world().icon, Some((Rect { x: 260, y: 310, w: 1900, h: 210 }, 144)));
    assert_eq!(t.world().suggests.len(), 1, "the engine is not asked again");

    // minimized: no end comes; a reading of another focus ends the hiding
    t.o.on_window_moving(t.now);
    assert_eq!(t.shown(), None);
    t.world().focus = 11;
    t.now += 30;
    t.read();
    assert_eq!(t.world().icon, Some((Rect { x: 260, y: 310, w: 1900, h: 210 }, 144)));
}

#[test]
fn screen_capture_setting_reaches_the_view_at_start_and_on_change() {
    let mut t = T::new("Hello");
    assert_eq!(t.world().capture, vec![true], "on by default, told once at start");
    let mut settings = Settings::default();
    settings.suggest.hide_from_capture = false;
    t.o.apply(settings.clone(), t.now);
    assert_eq!(t.world().capture, vec![true, false]);
    t.o.apply(settings, t.now);
    assert_eq!(t.world().capture, vec![true, false], "the same value is not sent again");
}

#[test]
fn a_field_without_a_font_gets_the_hint_in_the_line_in_the_default_family() {
    let mut t = T::new("Thanks for the quick");
    t.world().no_font = true;
    t.read();
    t.engine(word(101, " reply"));
    let f = t.world().view.clone().unwrap();
    assert_eq!(f.placement, Placement::Inline);
    assert!(f.font_guessed);
    assert_eq!(f.font.as_ref().unwrap().name.as_deref(), Some("Segoe UI"));
    assert_eq!(f.font.as_ref().unwrap().points, None);

    // the user chose a font for the app: it wins, also over a font the field reports
    let mut settings = writepilot_core::suggest::Settings::default();
    settings.rules.set(
        writepilot_core::rules::RuleKey::App("notepad.exe".into()),
        writepilot_core::suggest::AppRule { font: Some("SF Pro".into()), ..Default::default() },
    );
    for no_font in [true, false] {
        let mut t = T::with(settings.clone(), "Thanks for the quick");
        t.world().no_font = no_font;
        t.read();
        t.engine(word(101, " reply"));
        let f = t.world().view.clone().unwrap();
        assert_eq!((f.font.as_ref().unwrap().name.as_deref(), f.font_guessed), (Some("SF Pro"), true));
    }

    // Telegram: its caret stands above its text in tall fields, the panel
    let mut t = T::new("Thanks for the quick");
    t.world().no_font = true;
    t.world().app = "Telegram.exe".into();
    t.read();
    t.engine(word(101, " reply"));
    let f = t.world().view.clone().unwrap();
    assert_eq!((f.placement, f.font_guessed), (Placement::Mirror, false));

    // no caret: nothing to place the line by, the panel
    let mut t = T::new("Thanks for the quick");
    t.world().no_font = true;
    t.world().no_geometry = true;
    t.read();
    t.engine(word(101, " reply"));
    assert!(t.world().view.as_ref().is_none_or(|f| f.placement == Placement::Mirror && !f.font_guessed));
}

/// A reading held back as told before the caret's move does not end the wait for the
/// key. Before, it gave the hook the snapshot from before the Space and `Tab` typed the hint with its leading space: two
/// spaces in the field.
#[test]
fn tab_after_a_space_told_early_does_not_type_the_space_again() {
    let mut t = T::new("Thanks for the quick");
    // the reading came 30 ms after it was made, as on the machine: the hook's snapshot runs out by the reading's time,
    // and a later reading (the held one too) makes a new snapshot
    let r = reading_of(&mut t.world(), t.now - 30);
    let now = t.now;
    t.o.on_reading(r, now);
    let id = t.last_id();
    t.engine(done(id, " reply, I will check"));
    assert_eq!(t.shown().as_deref(), Some(" reply, I will check"));
    t.events();
    t.now += 200;
    assert_eq!(t.press(writepilot_core::keys::SCAN_SPACE, NO_MODS), Decision::Pass);
    // Qt: the space comes after the unmoved caret for one reading
    t.world().after = " ".into();
    t.now += 25;
    t.read();
    assert!(t.events().contains(&RuntimeEvent::ReadingHeld));
    t.now += 10;
    // the hint is not accepted by a reading without the Space: Tab waits for the reading after the key
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AwaitHint { .. }))));
    assert!(t.world().inserted.is_empty(), "nothing typed: {:?}", t.world().inserted);
    // the reading after the key shows the space before the caret; the waiting Tab takes the rest without it
    t.world().after.clear();
    t.world().before.push(' ');
    t.now += 65;
    t.read();
    t.o.pump_accept(t.now);
    assert_eq!(t.world().inserted, vec!["reply,".to_string()], "the first word, no second space");
    assert!(!t.world().to_app.contains(&SCAN_TAB));
}

/// The log tells another text in place of the hint only when no key of the user came
/// in between — the Telegram flicker (a brief other text, then the hint back), not a letter typed off the hint.
#[test]
fn only_a_replacement_without_a_key_is_told_as_the_flicker() {
    let mut t = T::new("Thanks for the quick");
    t.read();
    let first = t.last_id();
    t.engine(done(first, " reply, see you"));
    t.events();
    // a letter off the hint: typing
    t.now += 300;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    t.world().before.push('n');
    t.read();
    let second = t.last_id();
    t.now += 40;
    t.engine(done(second, "ote"));
    assert_eq!(t.shown().as_deref(), Some("ote"));
    let ev = t.events();
    assert!(!ev.iter().any(|e| matches!(e, RuntimeEvent::SuggestionReplaced { .. })), "typing is not the flicker: {ev:?}");
    // the field changes with no key (a program's autocorrection) and another text takes the hint's place
    t.now += 90;
    t.world().before = "Thanks for the quick m".into();
    t.read();
    let third = t.last_id();
    assert_ne!(third, second);
    t.engine(done(third, "ice"));
    assert_eq!(t.shown().as_deref(), Some("ice"));
    assert_eq!(
        t.events().into_iter().filter(|e| matches!(e, RuntimeEvent::SuggestionReplaced { .. })).collect::<Vec<_>>(),
        vec![RuntimeEvent::SuggestionReplaced { shown_ms: 90 }]
    );
}

/// The model writes its answer word by word, and each word lengthens the hint at its end. That is the
/// same suggestion growing, not another text in its place: a real log had 534 "replacements", in
/// series of 4–10 words 0–20 ms apart, each one a word of a reply being written.
#[test]
fn words_of_a_reply_being_written_are_not_the_flicker() {
    let mut t = T::new("Thanks for the quick");
    t.read();
    let first = t.last_id();
    t.now += 12;
    t.engine(word(first, " reply"));
    t.now += 8;
    t.engine(word(first, " reply, see"));
    t.now += 8;
    t.engine(word(first, " reply, see you"));
    t.now += 8;
    t.engine(done(first, " reply, see you soon"));
    assert_eq!(t.shown().as_deref(), Some(" reply, see you soon"));
    // a letter of the hint typed while the model still writes: the hint starts later and ends later
    let mut t2 = T::new("Thanks for the quick");
    t2.read();
    let id = t2.last_id();
    t2.engine(word(id, " reply"));
    t2.world().before.push(' ');
    t2.read();
    t2.engine(word(id, " reply, see"));
    assert_eq!(t2.shown().as_deref(), Some("reply, see"));
    let replaced = |ev: Vec<RuntimeEvent>| ev.into_iter().filter(|e| matches!(e, RuntimeEvent::SuggestionReplaced { .. })).count();
    assert_eq!(replaced(t.events()), 0);
    assert_eq!(replaced(t2.events()), 0);
}

/// A typed letter that leaves the suggestion behind does not blink it off and on. The old hint stays
/// (taking no keys) until the new one replaces it in place, or until `FADE_MS` pass without one.
#[test]
fn a_typed_letter_replaces_the_hint_in_place_instead_of_blinking_it() {
    let mut t = T::new("Thanks for the quick");
    t.read();
    let first = t.last_id();
    t.engine(done(first, " reply, see you"));
    assert_eq!(t.shown().as_deref(), Some(" reply, see you"));
    t.events();
    t.now += 300;
    t.world().before = "Thanks for the quick n".into();
    t.read();
    let second = t.last_id();
    assert_ne!(second, first);
    assert_eq!(t.shown().as_deref(), Some(" reply, see you"), "the old hint waits for the new one");
    assert!(
        !t.events().iter().any(|e| matches!(e, RuntimeEvent::SuggestionHidden { .. })),
        "nothing was hidden"
    );
    // the old hint is not the logic's any more: Tab would take nothing of it (it waits for the new
    // suggestion and takes that one's first word, see the `Tab` waiting tests below); a key that changes nothing keeps this test on
    // its subject, the replacement in place
    assert_eq!(t.press(0xE04D, NO_MODS), Decision::Pass, "Right at the end of the text");
    t.now += 40;
    t.read(); // the application treated the key as a no-op in this fixture
    t.engine(done(second, "ote"));
    assert_eq!(t.shown().as_deref(), Some("ote"), "replaced in place");
    // another text after a key of the user (here Right) is typing, not the field's flicker: not logged
    assert_eq!(
        t.events().into_iter().filter(|e| !matches!(e, RuntimeEvent::SuggestionShown { .. })).collect::<Vec<_>>(),
        vec![]
    );
    // a letter after which nothing new comes: the hint goes after FADE_MS, not before
    t.now += 200;
    t.world().before = "Thanks for the quick nx".into();
    t.read();
    t.wait(super::FADE_MS - 1);
    assert_eq!(t.shown().as_deref(), Some("ote"));
    t.wait(1);
    assert_eq!(t.shown(), None);
    assert_eq!(
        t.events(),
        vec![RuntimeEvent::SuggestionHidden { shown_ms: 200 + super::FADE_MS, reason: writepilot_core::suggest::HideReason::TextChanged }]
    );
}

/// A click into the text (the same text, the caret elsewhere) hides the hint at once; the old hint is
/// not carried to the new caret.
#[test]
fn a_click_into_the_text_hides_the_hint_at_once() {
    let mut t = T::new("Call me when you can");
    let settings = Settings {
        suggest: writepilot_core::suggest::Settings { complete_inside: true, ..Default::default() },
        ..Settings::default()
    };
    t.o.apply(settings, t.now);
    t.read();
    let id = t.last_id();
    t.engine(done(id, " tomorrow"));
    assert_eq!(t.shown().as_deref(), Some(" tomorrow"));
    t.events();
    t.now += 700;
    {
        let mut w = t.world();
        w.before = "Call me when".into();
        w.after = " you can".into();
    }
    t.read();
    assert_eq!(t.shown(), None);
    assert_eq!(
        t.events().into_iter().filter(|e| matches!(e, RuntimeEvent::SuggestionHidden { .. })).collect::<Vec<_>>(),
        vec![RuntimeEvent::SuggestionHidden { shown_ms: 700, reason: writepilot_core::suggest::HideReason::CaretMoved }]
    );
}

// --- a quick second Space ends the sentence with a period ---

const SCAN_SPACE: u16 = writepilot_core::keys::SCAN_SPACE;

impl T {
    /// `Space` pressed `after` ms after the previous key; when it passes the field takes it, and the reader reports
    /// it `read` ms later (no report for `None`).
    fn space(&mut self, after: u64, read: Option<u64>) -> Decision {
        self.now += after;
        let d = self.press(SCAN_SPACE, NO_MODS);
        if d == Decision::Pass {
            self.world().before.push(' ');
            if let Some(ms) = read {
                self.now += ms;
                self.read();
            }
        }
        d
    }
}

#[test]
fn two_quick_spaces_put_a_period_in_place_of_the_first_space() {
    let mut t = T::new("Hello world");
    t.read();
    assert_eq!(t.space(100, Some(25)), Decision::Pass);
    assert_eq!(t.space(150, None), Decision::Swallow(Some(Command::DoubleSpace { key: Chord::new(SCAN_SPACE, NO_MODS) })));
    assert_eq!(t.world().before, "Hello world. ");
    assert_eq!(t.world().inserted, vec![". ".to_string()]);
    assert_eq!(t.world().to_app, vec![SCAN_SPACE, SCAN_BACKSPACE], "the first Space, then its removal");
    // the user's keys wait while «. » goes in
    assert_eq!(t.world().input_log, ["hold:400", "key:0xe", "insert:. ", "release"]);
}

#[test]
fn a_second_space_before_the_first_is_read_waits_for_the_reading() {
    let mut t = T::new("Hello world");
    t.read();
    assert_eq!(t.space(100, None), Decision::Pass);
    let reads = t.world().read_requests;
    assert_eq!(t.space(60, None), Decision::Swallow(Some(Command::DoubleSpace { key: Chord::new(SCAN_SPACE, NO_MODS) })));
    assert!(t.world().inserted.is_empty(), "nothing is typed on a reading without the first Space");
    assert!(t.world().read_requests > reads, "the field is read at once");
    assert!(t.o.next_wake().is_some_and(|w| w <= t.now + 150));
    assert_eq!(t.world().input_log, ["hold:400"], "keys pressed while the reading is awaited wait too");
    t.now += 20;
    t.read();
    assert_eq!(t.world().before, "Hello world. ");
    assert_eq!(t.world().input_log, ["hold:400", "key:0xe", "insert:. ", "release"]);
}

#[test]
fn focus_change_releases_a_deferred_double_space_hold_without_replaying_its_space() {
    let mut t = T::new("Hello world");
    t.read();
    assert_eq!(t.space(100, None), Decision::Pass);
    assert!(matches!(t.space(60, None), Decision::Swallow(Some(Command::DoubleSpace { .. }))));
    assert_eq!(t.world().input_log, ["hold:400"]);
    assert!(t.o.space_due.is_some());
    let barrier = t.world().seq + 1;
    t.o.on_focus_changed(barrier, t.now);
    assert_eq!(t.world().input_log, ["hold:400", "release"]);
    assert_eq!(t.world().keys_at_generic_release, [KeySnapshot::default()],
        "generic replay sees no old double-space or completion offer");
    assert!(t.o.space_due.is_none());
    t.wait(500);
    assert_eq!(t.world().to_app, [SCAN_SPACE], "only the original first Space reached its field");
    assert!(t.world().inserted.is_empty());
    assert_eq!(t.world().input_log, ["hold:400", "release"], "release once, with no delayed period or Space");
}

#[test]
fn a_second_space_with_no_reading_in_time_or_a_key_after_it_stays_a_space() {
    let space = Decision::Swallow(Some(Command::DoubleSpace { key: Chord::new(SCAN_SPACE, NO_MODS) }));
    let mut t = T::new("Hello world");
    t.read();
    t.space(100, None);
    assert_eq!(t.space(60, None), space);
    t.wait(100);
    assert_eq!(t.world().to_app, vec![SCAN_SPACE], "not yet");
    t.wait(60);
    assert_eq!(t.world().to_app, vec![SCAN_SPACE, SCAN_SPACE], "an ordinary Space after the wait");
    assert!(t.world().inserted.is_empty());
    assert_eq!(t.world().input_log, ["hold:400", "key:0x39", "release"], "the held keys go after the Space");
    // a letter typed before the reading came
    let mut t = T::new("Hello world");
    t.read();
    t.space(100, None);
    assert_eq!(t.space(60, None), space);
    t.now += 30;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    assert_eq!(t.world().to_app, vec![SCAN_SPACE, SCAN_LETTER, SCAN_SPACE]);
    t.now += 25;
    t.read();
    assert!(t.world().inserted.is_empty(), "the reading after the letter types no period");
    assert!(!t.world().to_app.contains(&SCAN_BACKSPACE));
}

/// A typed letter that leaves the suggestion behind and makes a typo fix at
/// once. The fix takes the window: the fading suggestion is not drawn again over it, and when `FADE_MS` pass the fix
/// is still on screen, so `Tab` only replaces with a fix the user sees.
#[test]
fn a_fix_drawn_while_the_hint_fades_is_not_covered_by_it() {
    let mut t = T::new("I will see you");
    t.o.set_speller(std::sync::Arc::new(writepilot_core::typo::Speller::builtin()));
    t.read();
    let id = t.last_id();
    t.engine(done(id, " soon"));
    assert_eq!(t.shown().as_deref(), Some(" soon"));
    t.events();
    t.now += 300;
    t.world().before = "I will see you tomorow ".into();
    t.read();
    let fix = t.world().fix.clone();
    assert!(fix.as_ref().is_some_and(|(_, f)| f.contains("tomorrow")), "{fix:?}");
    assert_eq!(t.shown(), None, "the fading suggestion gave the window to the fix");
    assert_eq!(
        t.events().into_iter().filter(|e| matches!(e, RuntimeEvent::SuggestionHidden { .. })).collect::<Vec<_>>(),
        vec![RuntimeEvent::SuggestionHidden { shown_ms: 300, reason: writepilot_core::suggest::HideReason::TextChanged }]
    );
    let shows = t.world().shows.len();
    t.wait(super::FADE_MS);
    assert_eq!(t.world().fix, fix, "the fix stays");
    assert_eq!(t.world().shows.len(), shows, "nothing was drawn over it");
    assert!(t.events().is_empty(), "the suggestion was not hidden twice");
}

/// A replacement that is not confirmed leaves the variant in the clipboard
/// (`crates/replace`), and the window says so instead of «typing failed».
#[test]
fn an_unconfirmed_replacement_tells_the_window_the_variant_is_in_the_clipboard() {
    for (left, kind) in [(true, crate::RewriteRefusal::InClipboard), (false, crate::RewriteRefusal::InputFailed)] {
        let mut t = T::new("Note: ");
        t.read();
        let id = start_rewrite(&mut t, "fix me please now");
        t.engine(done(id, "Please fix me now."));
        t.world().not_confirmed = Some(left);
        t.events();
        assert!(matches!(t.press(SCAN_ENTER, NO_MODS), Decision::Swallow(Some(Command::RewriteAccept { .. }))));
        let refused: Vec<_> = t.events().into_iter().filter_map(|e| match e {
            RuntimeEvent::RewriteRefused { kind, .. } => Some(kind),
            _ => None,
        }).collect();
        assert_eq!(refused, vec![kind], "left in the clipboard: {left}");
        assert!(t.world().gate.snapshot().rewrite_open, "the window stays with the variant");
    }
}

#[test]
fn the_baseline_is_fitted_to_the_screen_only_with_the_screen_context_on() {
    use overlay::{FitRange, PixelFit};
    // off (the default): no fit, Telegram in the panel as before
    let mut t = T::new("Thanks for the quick");
    t.read();
    t.engine(word(101, " reply"));
    assert_eq!(t.world().view.clone().unwrap().pixel_fit, None);

    // on: a fit within the line for an ordinary field
    let mut t = T::full(with_screen(), "Thanks for the quick", Vec::new());
    t.read();
    t.engine(word(101, " reply"));
    let f = t.world().view.clone().unwrap();
    assert_eq!(f.pixel_fit, Some(PixelFit { range: FitRange::Line, required: false }));
    assert_eq!(f.placement, Placement::Inline);

    // on, Telegram: the hint asks for the line in the default family, fitted anywhere in the field, the panel without
    // a reliable fit (the window decides)
    let mut t = T::full(with_screen(), "Thanks for the quick", Vec::new());
    t.world().no_font = true;
    t.world().app = "Telegram.exe".into();
    t.read();
    t.engine(word(101, " reply"));
    let f = t.world().view.clone().unwrap();
    assert_eq!(f.pixel_fit, Some(PixelFit { range: FitRange::Field, required: true }));
    assert_eq!((f.placement, f.font_guessed, f.font.as_ref().unwrap().name.as_deref()), (Placement::Inline, true, Some("Segoe UI")));
}

#[test]
fn delayed_draw_does_not_offer_tab_before_acknowledgement() {
    let mut t = T::new("An unfinished thought");
    t.world().draw_pending = true;
    t.read();
    t.engine(done(t.last_id(), " continues"));
    assert_eq!(t.press(SCAN_TAB, NO_MODS), Decision::Pass);
    assert!(t.world().inserted.is_empty());
}

#[test]
fn qt_rendering_capability_follows_provider_instead_of_executable_name() {
    let mut t = T::full(with_screen(), "Thanks for the quick", Vec::new());
    t.world().no_font = true;
    t.world().app = "AyuGram.exe".into();
    let mut reading = reading_of(&mut t.world(), 0);
    reading.field.class_name = "class Ui::InputField::Inner".into();
    reading.field.framework_id = "Qt".into();
    t.o.on_reading(reading, 0);
    t.engine(word(101, " reply"));
    let f = t.world().view.clone().unwrap();
    assert_eq!(f.pixel_fit, Some(overlay::PixelFit { range: overlay::FitRange::Field, required: true }));
}

#[test]
fn blank_line_preview_waits_for_layout_host_and_actual_render() {
    use crate::PreviewPreparation::{Pending, Ready};
    let mut t = T::new("An unfinished thought");
    {
        let mut w = t.world();
        w.reserve_supported = true;
        w.wrap_preparation = Pending;
        w.reserve_preparation = Pending;
        w.draw_pending = true;
    }
    t.read();
    t.engine(done(t.last_id(), " continues tomorrow"));
    assert_eq!(t.shown(), None, "hidden layout must not flash a mirror panel");
    assert!(t.world().reserve_calls.is_empty());
    assert!(!t.world().presentation_checks.as_ref().unwrap().visibility().offered);
    {
        let mut w = t.world();
        w.wrap_preparation = Ready { additional_lines: 2 };
        w.wrap_changed = true;
    }
    t.wait(1);
    assert!(t.world().reserve_calls.is_empty(), "a completed layout is resolved against a fresh source reading");
    t.read();
    assert_eq!(t.world().reserve_calls, vec![2]);
    assert_eq!(t.shown(), None, "host preparation does not draw the overlay");
    {
        let mut w = t.world();
        w.reserve_preparation = Ready { additional_lines: 2 };
        w.reserve_changed = true;
    }
    t.wait(1);
    assert_eq!(t.shown(), None, "host acknowledgement must await a fresh field reading");
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" continues tomorrow"));
    assert!(!t.world().presentation_checks.as_ref().unwrap().visibility().offered,
        "native space is not the rendered hint");
    t.world().draw_pending = false;
    t.render_if_ready();
    assert!(t.world().presentation_checks.as_ref().unwrap().visibility().offered);
}

#[test]
fn native_cleanup_blocks_even_the_plain_overlay_fallback() {
    let mut t = T::new("An unfinished thought");
    t.read();
    let id = t.last_id();
    t.engine(word(id, " continues"));
    assert!(t.shown().is_some());
    t.world().preview_blocked = true;
    t.engine(word(id, " continues tomorrow"));
    assert_eq!(t.shown(), None, "a renderer ACK cannot be followed by a new show during native reflow");
    assert!(!t.world().presentation_checks.as_ref().unwrap().visibility().offered);
    t.world().preview_blocked = false;
    t.world().reserve_changed = true;
    t.wait(1);
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" continues tomorrow"));
}

#[test]
fn acceptance_pending_keeps_runtime_responsive_and_does_not_insert_inline() {
    let mut t = T::new("An unfinished thought");
    t.read();
    t.engine(done(t.last_id(), " continues tomorrow"));
    t.world().acceptance_pending = true;
    t.press(SCAN_TAB, NO_MODS);
    assert!(t.world().inserted.is_empty(), "the worker has not answered");
    assert!(!t.world().input_log.iter().any(|s| s == "accept-release"));
    t.o.on_window_moving(t.now);
    assert_eq!(t.shown(), None, "the loop can process window movement while insertion waits");
}

#[test]
fn only_matching_render_ack_emits_shown_and_device_failure_revokes_tab() {
    let mut t = T::new("An unfinished thought");
    t.world().draw_pending = true;
    t.read();
    let id = t.last_id();
    t.engine(word(id, " continues"));
    let old = t.world().presentations[0].clone().unwrap();
    assert!(!t.events().iter().any(|e| matches!(e, RuntimeEvent::SuggestionShown { .. })));
    t.engine(word(id, " continues tomorrow"));
    let current = t.world().presentations[0].clone().unwrap();
    old.complete(true);
    // Success from an unrelated pane has no authority over this pending hint.
    let list = crate::Presentation::pending(current.generation, crate::PresentationKind::List);
    list.complete(true);
    t.o.finish();
    assert!(!t.world().presentation_checks.as_ref().unwrap().visibility().offered);
    assert!(!t.events().iter().any(|e| matches!(e, RuntimeEvent::SuggestionShown { .. })));
    current.complete(true);
    t.o.finish();
    assert!(t.world().gate.snapshot().offered.is_some());
    assert_eq!(t.events().iter().filter(|e| matches!(e, RuntimeEvent::SuggestionShown { .. })).count(), 1);
    current.fail(); // timer-driven device redraw failed, without another show
    t.o.finish();
    assert!(!t.world().presentation_checks.as_ref().unwrap().visibility().offered);
    assert_eq!(t.press(SCAN_TAB, NO_MODS), Decision::Pass);
}

#[test]
fn hide_before_delayed_draw_does_not_revive_tab_or_shown_event() {
    let mut t = T::new("An unfinished thought");
    t.world().draw_pending = true;
    t.read();
    t.engine(done(t.last_id(), " continues"));
    let receipt = t.world().presentations[0].clone().unwrap();
    t.world().before.clear();
    t.read();
    receipt.complete(true);
    t.o.finish();
    assert!(t.world().gate.snapshot().offered.is_none());
    assert!(!t.events().iter().any(|e| matches!(e, RuntimeEvent::SuggestionShown { .. })));
}

fn waiting_acceptance() -> T {
    let mut t = T::new("An unfinished thought");
    t.read();
    t.engine(word(t.last_id(), " continues tomorrow"));
    t.world().acceptance_pending = true;
    t.press(SCAN_TAB, NO_MODS);
    assert!(t.world().inserted.is_empty());
    t
}

fn answer_acceptance(t: &mut T, request: &crate::acceptance::AcceptRequest, outcome: crate::acceptance::AcceptOutcome) {
    t.world().accept_results.push(crate::acceptance::AcceptResult { id: request.id, target: request.target.clone(), lease: request.lease, outcome });
    t.o.pump_accept(t.now);
}

#[test]
fn pending_acceptance_keeps_the_same_window_lease_and_cancels_on_replacement() {
    let mut t = T::new("An unfinished thought");
    t.world().source_lease = writepilot_field::SourceLease::new(|| true);
    t.read();
    t.engine(word(t.last_id(), " continues tomorrow"));
    t.world().acceptance_pending = true;
    t.press(SCAN_TAB, NO_MODS);
    let request = t.world().accept_jobs.front().unwrap().clone();

    t.read(); // The field still holds the expected pre-insertion text.
    assert_eq!(t.o.pending_accept.as_ref().unwrap().request.id, request.id);
    assert!(request.cancellation.begin_mutation());
    t.world().before.push_str(&request.text);
    t.read(); // The expected insertion is visible, and the worker result is still pending.
    assert_eq!(t.o.pending_accept.as_ref().unwrap().request.id, request.id);
    assert!(!t.events().iter().any(|event| matches!(event, RuntimeEvent::AcceptanceCancelled { .. })));

    t.world().source_lease = writepilot_field::SourceLease::new(|| true);
    t.read(); // Only the window lease differs from the last reading.
    assert!(t.o.pending_accept.is_none());
    assert!(t.events().contains(&RuntimeEvent::AcceptanceCancelled {
        id: request.id,
        at_ms: t.now,
        replay_requested: false,
        reason: crate::AcceptanceCancelReason::ReadingTargetChanged,
    }));
}

#[test]
fn acceptance_diagnostics_report_exact_cancellation_boundary_once() {
    use crate::AcceptanceCancelReason as Reason;
    for (reason, replay) in [
        (Reason::Shutdown, true), (Reason::SettingsChanged, true),
        (Reason::KeyPassed, false), (Reason::ReadingTargetChanged, false), (Reason::FocusChanged, false),
        (Reason::WindowMoving, false), (Reason::DeadlineExpired, true),
        (Reason::ResultCancelled, false),
    ] {
        let mut t = waiting_acceptance();
        let request = t.world().accept_jobs.front().unwrap().clone();
        assert!(t.events().contains(&RuntimeEvent::AcceptanceStarted {
            id: request.id, at_ms: t.now, deadline_ms: request.lease.deadline_ms,
        }));
        t.now += 17;
        match reason {
            Reason::Shutdown => t.o.stop(),
            Reason::SettingsChanged => t.o.apply(Settings::default(), t.now),
            Reason::KeyPassed => t.o.on_hook(HookEvent::KeyPassed { at_ms: t.now }, t.now),
            Reason::ReadingTargetChanged => { t.world().focus += 1; t.read(); },
            Reason::FocusChanged => { let seq = t.world().seq + 1; t.o.on_focus_changed(seq, t.now); },
            Reason::WindowMoving => t.o.on_window_moving(t.now),
            Reason::DeadlineExpired => { t.now = request.lease.deadline_ms; t.o.pump_accept(t.now); },
            Reason::ResultCancelled => {
                request.cancellation.cancel();
                answer_acceptance(&mut t, &request, crate::acceptance::AcceptOutcome::refused(InputError::KeyboardDelayExpired));
            },
            _ => unreachable!(),
        }
        let cancellations: Vec<_> = t.events().into_iter().filter_map(|event| match event {
            RuntimeEvent::AcceptanceCancelled { id, reason, replay_requested, .. } => Some((id, reason, replay_requested)),
            _ => None,
        }).collect();
        assert_eq!(cancellations, [(request.id, reason, replay)]);
        t.o.stop();
        answer_acceptance(&mut t, &request, crate::acceptance::AcceptOutcome::refused(InputError::KeyboardDelayExpired));
        assert!(!t.events().iter().any(|event| matches!(event, RuntimeEvent::AcceptanceCancelled { .. })));
    }
}

#[test]
fn acceptance_diagnostics_identify_context_changes_without_field_text() {
    for changed in 0..6 {
        let mut t = waiting_acceptance();
        let request = t.world().accept_jobs.front().unwrap().clone();
        t.events();
        let mut reading = reading_of(&mut t.world(), t.now);
        match changed {
            0 => reading.field.before = "private changed prefix".into(),
            1 => reading.field.after = "private changed suffix".into(),
            2 => reading.field.has_selection = true,
            3 => reading.field.composing = true,
            4 => reading.field.readable = false,
            5 => reading.field.read_only = true,
            _ => unreachable!(),
        }
        t.o.on_reading(reading, t.now);
        let expected = RuntimeEvent::AcceptanceCancelled {
            id: request.id, at_ms: t.now, replay_requested: true,
            reason: crate::AcceptanceCancelReason::ReadingContextChanged {
                before_changed: changed == 0, after_changed: changed == 1,
                selection_present: changed == 2, composing: changed == 3,
                unreadable: changed == 4, read_only: changed == 5,
            },
        };
        assert!(t.events().contains(&expected));
        assert!(!format!("{expected:?}").contains("private"));
        assert!(!format!("{expected:?}").contains(&request.before));
        assert!(!format!("{expected:?}").contains(&request.text));
    }
}

#[test]
fn pending_acceptance_preserves_streamed_remainder_fonts_and_counts_completion_once() {
    let mut t = waiting_acceptance();
    let request = t.world().accept_jobs.front().unwrap().clone();
    t.engine(word(t.last_id(), " continues tomorrow morning"));
    assert!(request.cancellation.begin_mutation());
    t.world().before.push_str(&request.text);
    let mut reading = reading_of(&mut t.world(), t.now);
    reading.geometry.font.as_mut().unwrap().points = Some(22.0);
    t.o.on_reading(reading, t.now);
    assert!(!t.events().iter().any(|e| matches!(e,
        RuntimeEvent::Completed { .. } | RuntimeEvent::AcceptanceCancelled { .. })),
        "the in-flight mutation is neither completed nor misreported as a context cancellation");
    answer_acceptance(&mut t, &request, crate::acceptance::AcceptOutcome { mutation: crate::acceptance::MutationRisk::Confirmed, result: Ok(()) });
    t.render_if_ready();
    assert_eq!(t.shown().as_deref(), Some(" tomorrow morning"));
    assert_eq!(t.world().view.as_ref().unwrap().font.as_ref().unwrap().points, Some(22.0));
    let completed = t.events().iter().filter(|e| matches!(e, RuntimeEvent::Completed { .. })).count();
    assert_eq!(completed, 1);
    answer_acceptance(&mut t, &request, crate::acceptance::AcceptOutcome { mutation: crate::acceptance::MutationRisk::Confirmed, result: Ok(()) });
    assert!(!t.events().iter().any(|e| matches!(e, RuntimeEvent::Completed { .. })));
    assert_eq!(t.world().input_log.iter().filter(|s| *s == "accept-release").count(), 1);
}

#[test]
fn possible_partial_mutation_never_returns_tab_or_runs_fallback() {
    let mut t = waiting_acceptance();
    let request = t.world().accept_jobs.front().unwrap().clone();
    answer_acceptance(&mut t, &request, crate::acceptance::AcceptOutcome {
        mutation: crate::acceptance::MutationRisk::Possible,
        result: Err(InputError::InputPartiallyRejected { sent: 2, expected: 4 }),
    });
    assert!(t.world().inserted.is_empty());
    assert!(t.world().to_app.is_empty());
    assert_eq!(t.world().input_log, ["accept-release"]);
    assert_eq!(t.world().offers_at_accept_release, [None]);
}

#[test]
fn expired_slow_acceptance_is_cancelled_and_late_result_cannot_mutate_or_release_again() {
    let mut t = waiting_acceptance();
    let request = t.world().accept_jobs.front().unwrap().clone();
    t.now = request.lease.deadline_ms;
    t.o.pump_accept(t.now);
    assert!(request.cancellation.cancelled());
    assert_eq!(t.world().to_app, [SCAN_TAB]);
    t.world().acceptance_pending = false;
    t.o.pump_accept(t.now + 600); // the slow provider finally returns after >2 s
    assert!(t.world().inserted.is_empty());
    assert_eq!(t.world().input_log.iter().filter(|s| *s == "accept-release").count(), 1);
}

#[test]
fn old_result_after_focus_change_cannot_release_new_acceptance() {
    let mut t = waiting_acceptance();
    let old = t.world().accept_jobs.front().unwrap().clone();
    {
        let mut w = t.world();
        w.focus = 20; w.element = 2; w.before = "Another unfinished thought".into();
    }
    t.read();
    assert!(old.cancellation.cancelled());
    t.engine(done(t.last_id(), " carries on"));
    t.press(SCAN_TAB, NO_MODS);
    let new = t.world().accept_jobs.back().unwrap().clone();
    assert_ne!(old.lease, new.lease);
    let releases = t.world().input_log.len();
    answer_acceptance(&mut t, &old, crate::acceptance::AcceptOutcome { mutation: crate::acceptance::MutationRisk::Possible, result: Ok(()) });
    assert_eq!(t.world().input_log.len(), releases);
    assert_eq!(t.world().accept_lease, Some(new.lease));
    assert!(!new.cancellation.cancelled());
}

#[test]
fn shutdown_cancels_acceptance_and_returns_the_key_once() {
    let mut t = waiting_acceptance();
    let request = t.world().accept_jobs.front().unwrap().clone();
    t.o.stop();
    assert!(request.cancellation.cancelled());
    t.world().acceptance_pending = false;
    t.o.pump_accept(t.now);
    assert!(t.world().inserted.is_empty());
    assert_eq!(t.world().to_app, [SCAN_TAB]);
    assert_eq!(t.world().input_log.iter().filter(|s| *s == "accept-release").count(), 1);
}


#[test]
fn same_element_context_change_while_clipboard_waits_cancels_before_input() {
    for selection in [false, true] {
        let mut t = waiting_acceptance();
        let request = t.world().accept_jobs.front().unwrap().clone();
        // The worker has passed its first read and is waiting for the clipboard.
        // A click changes caret/selection without changing HWND, PID or UIA element.
        if selection { t.world().has_selection = true; }
        else {
            t.world().before = "An unfinished".into();
            t.world().after = " thought".into();
        }
        t.read();
        assert!(request.cancellation.cancelled(), "same element is not the same insertion context");
        t.world().acceptance_pending = false;
        t.o.pump_accept(t.now + 500);
        assert!(t.world().inserted.is_empty());
        assert_eq!(t.world().to_app, [SCAN_TAB]);
    }
}

#[test]
fn precommit_reading_after_slow_confirmed_acceptance_does_not_discard_completion() {
    let mut t = waiting_acceptance();
    let request = t.world().accept_jobs.front().unwrap().clone();
    t.read(); // still the pre-insertion text, queued while the worker waits
    t.now += 500; // exceeds Suggester's unconfirmed-reading limit
    t.world().before.push_str(&request.text);
    answer_acceptance(&mut t, &request, crate::acceptance::AcceptOutcome {
        mutation: crate::acceptance::MutationRisk::Confirmed, result: Ok(()),
    });
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" tomorrow"));
    assert_eq!(t.events().iter().filter(|e| matches!(e, RuntimeEvent::Completed { .. })).count(), 1);
    t.read();
    assert!(!t.events().iter().any(|e| matches!(e, RuntimeEvent::Completed { .. })));
}

#[test]
fn confirmed_text_with_partial_packet_error_counts_once_without_replay() {
    let mut t = waiting_acceptance();
    let request = t.world().accept_jobs.front().unwrap().clone();
    t.world().before.push_str(&request.text);
    let outcome = crate::acceptance::AcceptOutcome {
        mutation: crate::acceptance::MutationRisk::Confirmed,
        result: Err(InputError::InputPartiallyRejected { sent: 2, expected: 4 }),
    };
    answer_acceptance(&mut t, &request, outcome.clone());
    t.read();
    let events = t.events();
    assert_eq!(events.iter().filter(|e| matches!(e, RuntimeEvent::Completed { .. })).count(), 1);
    assert!(events.iter().any(|e| matches!(e, RuntimeEvent::InputFailed { .. })));
    assert_eq!(t.shown().as_deref(), Some(" tomorrow"));
    assert!(t.world().to_app.is_empty());
    answer_acceptance(&mut t, &request, outcome);
    assert!(!t.events().iter().any(|e| matches!(e, RuntimeEvent::Completed { .. })));
    assert_eq!(t.world().input_log.iter().filter(|s| *s == "accept-release").count(), 1);
}

#[test]
fn clipboard_conflict_before_input_returns_original_tab_once() {
    let mut t = waiting_acceptance();
    let request = t.world().accept_jobs.front().unwrap().clone();
    let outcome = crate::acceptance::AcceptOutcome::refused(
        InputError::ClipboardChanged);
    answer_acceptance(&mut t, &request, outcome.clone());
    assert_eq!(t.world().to_app, [SCAN_TAB]);
    assert!(t.world().inserted.is_empty());
    answer_acceptance(&mut t, &request, outcome);
    assert_eq!(t.world().to_app, [SCAN_TAB]);
    assert_eq!(t.world().input_log.iter().filter(|s| *s == "accept-release").count(), 1);
}


#[test]
fn emoji_tab_immediately_after_visible_receipt_needs_no_runtime_poll() {
    let mut t = T::new("Funny :joy");
    t.world().draw_pending = true;
    t.read();
    let receipt = t.world().presentations[2].clone().expect("emoji list receipt");
    assert_eq!(receipt.status(), crate::PresentationStatus::Pending);
    receipt.complete(true); // renderer finishes while the runtime thread is idle
    t.now += 19;
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::ApplySwap { .. }))));
    assert_eq!(t.world().before, "Funny 😂");
}


#[test]
fn hint_accept_immediately_after_render_needs_no_runtime_poll() {
    let mut t = T::new("An unfinished thought");
    t.world().draw_pending = true;
    t.read();
    t.engine(done(t.last_id(), " continues tomorrow"));
    let receipt = t.world().presentations[0].clone().unwrap();
    assert!(receipt.staged());
    receipt.complete(true);
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptWord { .. }))));
    assert_eq!(t.world().inserted, [" continues"]);
    let events = t.events();
    assert_eq!(events.iter().filter(|e| matches!(e, RuntimeEvent::SuggestionShown { .. })).count(), 1);
}

#[test]
fn failed_or_revoked_receipt_blocks_tab_without_runtime_poll() {
    for revoke in [false, true] {
        let mut t = T::new("Funny :joy");
        t.world().draw_pending = true;
        t.read();
        let receipt = t.world().presentations[2].clone().unwrap();
        receipt.complete(true);
        if revoke { receipt.revoke(); } else { receipt.fail(); }
        receipt.complete(true); // a late success never revives a failed generation
        assert_eq!(t.press(SCAN_TAB, NO_MODS), Decision::Pass);
        assert_eq!(t.world().before, "Funny :joy");
    }
}

#[test]
fn a_visible_receipt_for_another_window_cannot_take_tab_before_a_new_reading() {
    let mut t = T::new("Funny :joy");
    t.world().draw_pending = true;
    t.read();
    t.world().presentations[2].clone().unwrap().complete(true);
    t.world().focus = 20; // native focus changed, runtime has not received its new reading
    assert_eq!(t.press(SCAN_TAB, NO_MODS), Decision::Pass);
}

#[test]
fn old_or_unrelated_visible_generation_cannot_enable_pending_replacement() {
    let mut t = T::new("An unfinished thought");
    t.world().draw_pending = true;
    t.read();
    let id = t.last_id();
    t.engine(word(id, " continues"));
    let old = t.world().presentations[0].clone().unwrap();
    t.engine(word(id, " continues tomorrow"));
    old.complete(true);
    let unrelated = crate::Presentation::pending(999, crate::PresentationKind::List);
    unrelated.stage();
    unrelated.complete(true);
    assert_eq!(t.press(SCAN_TAB, NO_MODS), Decision::Pass);
}

#[test]
fn edit_with_ai_uses_file_skills_and_replaces_once_only_after_done() {
    use writepilot_core::rewrite::{Action, Skills};
    let mut t = T::new("Note: ");
    t.read();
    open_rewrite(&mut t, "this sentence need fixing");
    let mut skills = Skills::default();
    skills.editor = vec!["SYNTHETIC_RUNTIME_SKILL".into(), "Tone: {tone}".into(), "Length: {length}".into()].into();
    t.o.rewrite_action_with_skills(Action::Custom("Rewrite as a programmer".into()), skills, true, Some(edit_owner(&t)), t.now);
    let id = rewrites(&t).last().unwrap().0;
    assert!(t.world().rewrite_instructions.last().unwrap().contains("SYNTHETIC_RUNTIME_SKILL"));
    assert!(t.world().rewrite_instructions.last().unwrap().contains("Rewrite as a programmer"));
    assert!(rewrites(&t).last().unwrap().1.contains("this sentence need fixing"));
    t.engine(token(id, "This sentence needs fixing."));
    assert!(t.world().replaced.is_empty(), "streaming is not character-by-character replacement");
    t.engine(done(id, "This sentence needs fixing."));
    assert_eq!(t.world().replaced, ["This sentence needs fixing."]);
    t.engine(done(id, "A late duplicate must not be applied."));
    assert_eq!(t.world().replaced.len(), 1);
}

#[test]
fn edit_with_ai_cancel_and_new_normal_action_revoke_automatic_replacement() {
    use writepilot_core::rewrite::{Action, Skills};
    for cancel in [false, true] {
        let mut t = T::new("Note: ");
        t.read();
        open_rewrite(&mut t, "this sentence need fixing");
        t.o.rewrite_action_with_skills(Action::Custom("Fix it".into()), Skills::default(), true, Some(edit_owner(&t)), t.now);
        let old = rewrites(&t).last().unwrap().0;
        if cancel {
            t.o.rewrite_cancel(t.now);
        } else {
            t.o.rewrite_action(Action::Fix, t.now);
        }
        t.engine(done(old, "An obsolete automatic result."));
        assert!(t.world().replaced.is_empty());
        if !cancel {
            let current = rewrites(&t).last().unwrap().0;
            assert_ne!(current, old);
            t.engine(done(current, "This sentence needs fixing."));
            assert!(t.world().replaced.is_empty(), "a later normal action needs its own Apply");
            t.o.rewrite_accept(t.now);
            assert_eq!(t.world().replaced, ["This sentence needs fixing."]);
        }
    }
}

#[test]
fn edit_with_ai_refuses_changed_source_and_keeps_the_generated_variant() {
    use writepilot_core::rewrite::{Action, Skills};
    let mut t = T::new("Note: ");
    t.read();
    open_rewrite(&mut t, "this sentence need fixing");
    t.o.rewrite_action_with_skills(Action::Custom("Fix it".into()), Skills::default(), true, Some(edit_owner(&t)), t.now);
    let id = rewrites(&t).last().unwrap().0;
    t.world().after.push_str(" changed while generating");
    t.engine(done(id, "This sentence needs fixing."));
    assert!(t.world().replaced.is_empty());
    assert!(t.events().iter().any(|event| matches!(event, RuntimeEvent::RewriteRefused { variant, .. }
        if variant == "This sentence needs fixing.")));
}


fn edit_owner(t: &T) -> crate::RewriteOwnership {
    let revision = crate::next_rewrite_revision();
    crate::RewriteOwnership { session_id: t.o.rewrite.as_ref().unwrap().id, revision,
        active: Arc::new(std::sync::atomic::AtomicBool::new(true)) }
}

#[test]
fn edit_with_ai_rejects_old_session_operations_and_revoked_completion() {
    use writepilot_core::rewrite::{Action, Skills};
    let mut t = T::new("Note: ");
    t.read();
    open_rewrite(&mut t, "first source sentence");
    let stale = edit_owner(&t);
    t.o.rewrite_cancel(t.now);
    open_rewrite(&mut t, "second source sentence");
    let before = rewrites(&t).len();
    t.o.rewrite_action_with_skills(Action::Custom("old prompt".into()), Skills::default(), true, Some(stale), t.now);
    assert_eq!(rewrites(&t).len(), before, "late IPC must not start on a later selection");
    let owner = edit_owner(&t);
    t.o.rewrite_action_with_skills(Action::Custom("current prompt".into()), Skills::default(), true, Some(owner.clone()), t.now);
    let id = rewrites(&t).last().unwrap().0;
    owner.active.store(false, std::sync::atomic::Ordering::Release);
    t.engine(done(id, "A revoked result must not replace anything."));
    assert!(t.world().replaced.is_empty());
}

#[test]
fn edit_with_ai_rejects_older_action_revision_in_same_capture() {
    use writepilot_core::rewrite::{Action, Skills};
    let mut t = T::new("Note: ");
    t.read();
    open_rewrite(&mut t, "source sentence");
    let old = edit_owner(&t);
    let newer = edit_owner(&t);
    t.o.rewrite_action_with_skills(Action::Fix, Skills::default(), false, Some(newer), t.now);
    let before = rewrites(&t).len();
    t.o.rewrite_action_with_skills(Action::Custom("old prompt".into()), Skills::default(), true, Some(old), t.now);
    assert_eq!(rewrites(&t).len(), before);
    let id = rewrites(&t).last().unwrap().0;
    t.engine(done(id, "Source sentence."));
    assert!(t.world().replaced.is_empty(), "the accepted normal action still needs Apply");
}


#[test]
fn invalid_edit_with_ai_is_acknowledged_and_cannot_apply_an_old_result() {
    use writepilot_core::rewrite::{Action, Skills};
    let mut t = T::new("Note: ");
    t.read();
    let old = start_rewrite(&mut t, "source sentence");
    t.engine(done(old, "Old result."));
    let owner = edit_owner(&t);
    let expected = (owner.session_id, owner.revision);
    t.events();
    t.o.rewrite_action_with_skills(Action::Custom(String::new()), Skills::default(), true, Some(owner), t.now);
    let events = t.events();
    let ack = events.iter().position(|e| matches!(e, RuntimeEvent::RewriteRestarted { session_id, revision }
        if (*session_id, *revision) == expected)).unwrap();
    let failed = events.iter().position(|e| matches!(e, RuntimeEvent::RewriteFailed { .. })).unwrap();
    assert!(ack < failed);
    t.o.rewrite_accept(t.now);
    assert!(t.world().replaced.is_empty());
}

#[test]
fn three_held_tabs_continue_after_each_confirmed_read_without_redrawing() {
    let settings = Settings {
        suggest: writepilot_core::suggest::Settings { record: true, ..Default::default() },
        ..Settings::default()
    };
    let mut t = T::full(settings, "I will send you the final report and thanks for the quick", Vec::new());
    t.read();
    t.engine(done(t.last_id(), " reply, see you"));
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptWord { .. }))));
    t.world().held_tabs = 2;
    t.world().draw_pending = true;
    assert_eq!(t.world().inserted, [" reply,"]);

    t.read();
    t.deliver_probes();
    t.o.pump_accept(t.now);
    assert_eq!(t.world().inserted, [" reply,", " see"]);
    assert_eq!(t.world().shows, [" reply, see you"]);

    t.read();
    t.deliver_probes();
    t.o.pump_accept(t.now);
    assert_eq!(t.world().inserted, [" reply,", " see", " you"]);
    assert_eq!(t.world().shows, [" reply, see you"]);

    t.read();
    assert!(t.world().view.is_none());
    assert!(t.world().accept_lease.is_none());
    assert!(t.world().to_app.is_empty());
    let events = t.events();
    assert_eq!(events.iter().filter(|e| matches!(e, RuntimeEvent::SuggestionShown { .. })).count(), 1);
    assert_eq!(events.iter().filter(|e| matches!(e, RuntimeEvent::SuggestionHidden { .. })).count(), 1);
    let completed: Vec<_> = events.iter().filter_map(|event| match event {
        RuntimeEvent::Completed { text, .. } => Some(text.as_str()),
        _ => None,
    }).collect();
    assert_eq!(completed, [" reply,", " see", " you"]);
    let day = Day::local(NOON, 0);
    assert_eq!(t.o.statistics(day, day).unwrap().total, Count { completed: 3, rewritten: 0 });
    t.o.stop();
    assert_eq!(t.world().store.samples.len(), 1);
    assert!(t.world().store.samples[0].0.accepted);
}

#[test]
fn failed_remainder_draw_checks_for_a_late_held_tab_before_releasing() {
    for stamped in [true, false] {
        let mut t = T::new("Thanks for the quick");
        t.read();
        t.engine(done(t.last_id(), " reply, see you"));
        t.press(SCAN_TAB, NO_MODS);
        t.world().draw_pending = true;
        t.read();
        let receipt = t.o.presentations[0].as_ref().unwrap().0.clone();
        let original = t.world().accept_lease.unwrap();
        assert_eq!(receipt.status(), crate::PresentationStatus::Pending);
        assert_eq!(t.world().inserted, [" reply,"]);
        assert!(t.world().to_app.is_empty());

        t.world().held_tabs = usize::from(stamped);
        t.world().probe_empty_queue = !stamped;
        receipt.complete(false);
        t.o.finish();
        assert!(t.o.probing_remainder());
        assert!(t.world().accept_lease.is_some());
        t.deliver_probes();
        t.o.pump_accept(t.now);
        if stamped {
            assert_eq!(t.world().inserted, [" reply,", " see"]);
            assert_eq!(t.world().accept_lease.unwrap().generation, original.generation);
            assert_ne!(t.world().accept_lease, Some(original));
            assert!(t.world().to_app.is_empty());
        } else {
            assert_eq!(t.world().inserted, [" reply,"]);
            assert!(t.world().accept_lease.is_none());
        }
    }
}

#[test]
fn continuation_requires_exact_confirmed_text_and_no_selection() {
    for (prefix, selection) in [
        ("Thanks for the quick", false),
        ("Thanks for the quick reply, typed", false),
        ("Thanks for the quick reply,", true),
    ] {
        let mut t = T::new("Thanks for the quick");
        t.read();
        t.engine(done(t.last_id(), " reply, see you"));
        t.press(SCAN_TAB, NO_MODS);
        {
            let mut w = t.world();
            w.held_tabs = 1;
            w.before = prefix.into();
            w.has_selection = selection;
            w.draw_pending = true;
        }
        t.read();
        t.deliver_probes();
        t.o.pump_accept(t.now);
        assert_eq!(t.world().held_tabs, 1);
        assert_eq!(t.world().inserted, [" reply,"]);
    }
}

#[test]
fn transferred_tab_returns_after_a_nonmatching_reading() {
    let (mut t, _) = with_transferred_tab();
    t.world().before.push_str(" edited");
    t.read();
    assert!(t.o.confirmed_remainder.as_ref().unwrap().probe.as_ref().unwrap().cancelled());
    assert_transferred_tab_reaches_app(t);
}

#[test]
fn transferred_tab_uses_the_new_visible_remainder_after_the_user_types_a_word() {
    let (mut t, _) = with_transferred_tab();
    t.world().held_suffix.clear();
    t.world().draw_pending = true;
    t.world().before.push_str(" see");
    t.read();
    t.deliver_probes();
    assert_eq!(t.world().inserted, [" reply,"]);
    assert!(t.world().replay_presses.is_empty(), "wait for the normal draw receipt");
    assert!(t.world().accept_lease.is_some());

    t.world().draw_pending = false;
    t.render_if_ready();
    t.replay_released_presses();
    t.read();
    assert_eq!(t.world().inserted, [" reply,", " you"]);
    assert!(t.world().to_app.is_empty());
    assert!(t.world().accept_lease.is_none());
}

#[test]
fn transferred_tab_returns_after_the_model_hides_the_remainder() {
    let (mut t, id) = with_transferred_tab();
    t.engine(done(id, " response instead"));
    assert!(t.o.confirmed_remainder.as_ref().unwrap().probe.as_ref().unwrap().cancelled());
    assert_transferred_tab_reaches_app(t);
}

#[test]
fn transferred_tab_returns_after_the_model_leaves_no_acceptable_word() {
    let (mut t, id) = with_transferred_tab();
    t.engine(word(id, " reply,"));
    assert!(!t.o.confirmed_remainder.as_ref().unwrap().probe.as_ref().unwrap().cancelled());
    let Some(HookEvent::AcceptContinuation { next: Some((_, command)), .. }) =
        t.world().probe_events.front().cloned() else { panic!("the Tab was handed off") };
    assert!(!t.o.current_remainder_accepts(&command));
    assert_transferred_tab_reaches_app(t);
}

fn with_transferred_tab() -> (T, u64) {
    let mut t = T::new("Thanks for the quick");
    t.read();
    let id = t.last_id();
    t.engine(word(id, " reply, see you"));
    t.press(SCAN_TAB, NO_MODS);
    t.world().held_tabs = 1;
    t.world().held_suffix.push_back(SCAN_LETTER);
    t.read();
    assert!(matches!(t.world().probe_events.front(), Some(HookEvent::AcceptContinuation { next: Some(_), .. })));
    (t, id)
}

fn assert_transferred_tab_reaches_app(mut t: T) {
    t.deliver_probes();
    t.render_if_ready();
    t.replay_released_presses();
    t.o.pump_accept(t.now);
    // the replayed Tab waits for the suggestion still being asked for and comes back when none is taken
    // in time; the real hook keeps the letter behind it (hook test declined_await_hint_replays_following_keys_at_the_new_
    // keys), this fake hook lets the letter through at once
    t.wait(crate::orchestrator::AWAIT_HINT_MS);
    let mut to_app = t.world().to_app.clone();
    to_app.sort_unstable();
    assert_eq!(to_app, [SCAN_TAB, SCAN_LETTER]);
    assert_eq!(t.world().inserted, [" reply,"]);
    assert!(t.world().accept_lease.is_none());
}

#[test]
fn single_tab_preserves_the_remainder_during_a_window_move_before_redraw() {
    for rejected_probe in [false, true] {
        let mut t = T::new("Thanks for the quick");
        t.read();
        t.engine(done(t.last_id(), " reply, see you"));
        t.press(SCAN_TAB, NO_MODS);
        t.world().draw_pending = true;
        t.world().probe_empty_queue = rejected_probe;
        t.read();
        t.deliver_probes();
        assert_eq!(t.o.presentations[0].as_ref().unwrap().0.status(), crate::PresentationStatus::Pending);
        t.events();

        t.o.on_window_moving(t.now);
        assert!(t.shown().is_none());
        let events = t.events();
        assert!(!events.iter().any(|event| matches!(event, RuntimeEvent::AcceptanceCancelled { .. })));
        assert!(!events.iter().any(|event| matches!(event,
            RuntimeEvent::SuggestionHidden { reason: writepilot_core::suggest::HideReason::FocusLost, .. })));
        t.world().moved = (40, 60);
        t.o.on_window_moved(t.now);
        t.world().draw_pending = false;
        t.read();

        assert_eq!(t.shown().as_deref(), Some(" see you"), "probe rejected: {rejected_probe}");
        assert!(t.world().presentation_checks.as_ref().unwrap().visibility().offered);
        assert_eq!(t.world().inserted, [" reply,"]);
        assert!(t.world().to_app.is_empty());
        assert!(t.world().accept_lease.is_none());
    }
}

#[test]
fn focus_move_and_settings_cancel_a_continuation_before_worker_input() {
    for stop in ["focus", "move", "settings", "deadline"] {
        let mut t = T::new("Thanks for the quick");
        t.read();
        t.engine(done(t.last_id(), " reply, see you"));
        t.press(SCAN_TAB, NO_MODS);
        t.world().held_tabs = 1;
        t.read();
        assert!(t.o.probing_remainder());
        assert_eq!(t.world().inserted, [" reply,"]);
        match stop {
            "focus" => {
                let seq = t.world().seq + 1;
                t.o.on_focus_changed(seq, t.now);
            }
            "move" => t.o.on_window_moving(t.now),
            "settings" => t.o.apply(Settings::default(), t.now),
            "deadline" => t.wait(1_500),
            _ => unreachable!(),
        }
        t.deliver_probes();
        t.o.pump_accept(t.now);
        assert_eq!(t.world().inserted, [" reply,"], "{stop}");
        assert!(t.world().accept_lease.is_none(), "{stop}");
        if stop == "settings" {
            t.replay_released_presses();
            assert_eq!(t.world().to_app, [SCAN_TAB]);
            assert_eq!(t.world().inserted, [" reply,"]);
            assert!(t.world().accept_lease.is_none());
        }
    }
}

#[test]
fn stream_after_the_previously_last_word_keeps_held_tab_waiting_for_visible() {
    let mut t = T::new("Thanks for the quick");
    t.read();
    let id = t.last_id();
    t.engine(word(id, " reply,"));
    assert_eq!(t.shown().as_deref(), Some(" reply,"));
    t.world().acceptance_pending = true;
    t.press(SCAN_TAB, NO_MODS);
    {
        let mut w = t.world();
        w.held_tabs = 1;
        w.held_shown_end = Some(7);
        w.draw_pending = true;
    }
    t.engine(done(id, " reply, see you"));
    t.world().acceptance_pending = false;
    t.o.pump_accept(t.now);
    assert_eq!(t.world().inserted, [" reply,"]);
    assert!(t.world().accept_lease.is_some());
    assert!(t.world().to_app.is_empty());

    t.read();
    t.deliver_probes();
    assert_eq!(t.world().inserted, [" reply,"]);
    assert_eq!(t.world().held_tabs, 1);
    assert_eq!(t.world().shows, [" reply,", " see you"]);
    assert!(t.world().accept_lease.is_some());
    assert!(t.world().to_app.is_empty());

    t.world().draw_pending = false;
    t.render_if_ready();
    assert!(t.world().accept_lease.is_none());
    assert_eq!(std::mem::take(&mut t.world().held_tabs), 1);
    t.press(SCAN_TAB, NO_MODS);
    assert_eq!(t.world().inserted, [" reply,", " see"]);
    assert!(t.world().to_app.is_empty());
}

#[test]
fn after_three_held_tabs_only_the_final_nonempty_remainder_is_drawn() {
    let mut t = T::new("Thanks for the quick");
    t.read();
    t.engine(done(t.last_id(), " reply, see you soon"));
    t.press(SCAN_TAB, NO_MODS);
    t.world().held_tabs = 2;
    t.world().draw_pending = true;
    for expected in ["Thanks for the quick reply, see", "Thanks for the quick reply, see you"] {
        t.read();
        t.deliver_probes();
        t.o.pump_accept(t.now);
        assert_eq!(t.world().before, expected);
        assert_eq!(t.world().shows, [" reply, see you soon"]);
    }
    t.read();
    assert_eq!(t.world().shows, [" reply, see you soon", " soon"]);
    assert!(t.world().accept_lease.is_some());
    t.world().draw_pending = false;
    t.render_if_ready();
    assert!(t.world().accept_lease.is_none());
}

/// Tab passed through to the application (no frame is confirmed on screen yet), then the field is read with the tab
/// at the end and asked again. The fix of this case is in the engine's token choice, so these pass before and after
/// it: they hold the orchestrator's side — the request carries the tab, a clean reply is shown, and a reply that starts
/// with a control character is still not shown.
fn reply_after_a_passed_tab(reply: &str) -> Option<String> {
    let mut t = T::new("I want to create a text rewriting application");
    t.read();
    let id = t.last_id();
    // No frame of this suggestion is confirmed on screen yet, so the tab passes through: words already confirmed
    // there would be accepted while the tail is redrawn.
    t.world().draw_pending = true;
    t.engine(word(id, " that can"));
    t.engine(word(id, " that can rewrite"));
    t.now += 20;
    assert_eq!(t.press(SCAN_TAB, NO_MODS), Decision::Pass);
    t.world().before.push('\t');
    t.engine(done(id, " that can rewrite any text"));
    t.world().draw_pending = false;
    t.now += 46;
    t.read();
    let (id2, typed) = t.world().suggests.last().cloned().expect("a request");
    assert_ne!(id2, id, "the reading with the tab asks again");
    assert!(typed.ends_with("application\t"), "{typed:?}");
    t.engine(done(id2, reply));
    t.wait(300);
    t.shown()
}

#[test]
fn after_a_passed_tab_a_clean_reply_is_shown_and_a_control_char_reply_is_not() {
    assert_eq!(reply_after_a_passed_tab("that allows users to input their").as_deref(), Some("that allows users to input their"));
    assert_eq!(reply_after_a_passed_tab("\nthat allows users to input their"), None);
}

#[test]
fn a_hook_notice_reaches_the_application_as_a_notice_not_as_hook_state() {
    let mut t = T::new("Thanks for the quick");
    t.events();
    t.o.on_hook(HookEvent::Notice(writepilot_hook::HookNotice::DelayedKeyTargetChanged), t.now);
    let events = t.events();
    assert!(events.contains(&RuntimeEvent::HookNotice(writepilot_hook::HookNotice::DelayedKeyTargetChanged)), "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, RuntimeEvent::Hook(_))), "{events:?}");
}

#[test]
fn every_hook_notice_code_is_a_report_label() {
    for notice in writepilot_hook::HookNotice::ALL {
        let line = serde_json::json!({"event": "runtime", "hook_notice": notice.code()});
        let clean = writepilot_core::telemetry::event(&line).expect("a runtime line is reportable");
        assert_eq!(clean["hook_notice"], notice.code(), "{notice:?} is missing from the report labels");
    }
}

#[test]
fn an_input_barrier_transition_reaches_the_application_as_a_barrier_state_not_as_hook_state() {
    let mut t = T::new("Thanks for the quick");
    t.events();
    t.o.on_hook(HookEvent::Barrier(writepilot_hook::BarrierState::CleanupUnconfirmed), t.now);
    let events = t.events();
    assert!(events.contains(&RuntimeEvent::InputBarrier(writepilot_hook::BarrierState::CleanupUnconfirmed)), "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, RuntimeEvent::Hook(_))), "{events:?}");
    t.o.on_hook(HookEvent::Barrier(writepilot_hook::BarrierState::Clear), t.now);
    let events = t.events();
    assert!(events.contains(&RuntimeEvent::InputBarrier(writepilot_hook::BarrierState::Clear)), "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, RuntimeEvent::Hook(_))), "{events:?}");
}

#[test]
fn every_input_barrier_code_is_a_report_label() {
    for state in writepilot_hook::BarrierState::ALL {
        let line = serde_json::json!({"event": "runtime", "input_barrier": state.code()});
        let clean = writepilot_core::telemetry::event(&line).expect("a runtime line is reportable");
        assert_eq!(clean["input_barrier"], state.code(), "{state:?} is missing from the report labels");
    }
}

/// The model writes a reply word by word; every word is a new frame whose own receipt is still pending when the user
/// presses Tab. The word already confirmed on screen stays acceptable while the tail is redrawn (QPC trace in Notepad,
/// d0e03eb: frame 380 visible, replaced by pending frame 381 12 ms later, Tab went to the application).
#[test]
fn tab_while_the_hint_grows_accepts_the_word_already_on_screen() {
    let mut t = T::new("An unfinished thought");
    t.read();
    let id = t.last_id();
    t.engine(word(id, " continues"));
    let shown = t.world().presentations[0].clone().unwrap();
    assert_eq!(shown.status(), crate::PresentationStatus::Visible);
    t.world().draw_pending = true;
    t.engine(word(id, " continues tomorrow"));
    let growing = t.world().presentations[0].clone().unwrap();
    assert_ne!(growing.generation, shown.generation);
    assert_eq!(growing.status(), crate::PresentationStatus::Pending);
    t.now += 20;
    let decision = t.press(SCAN_TAB, NO_MODS);
    assert!(matches!(decision, Decision::Swallow(Some(Command::AcceptWord { from: 0, to: 10, space: false, .. }))),
        "Tab takes the confirmed word, not the application: {decision:?}");
    assert!(!t.world().to_app.contains(&SCAN_TAB));
    assert_eq!(t.world().inserted, vec![" continues".to_string()]);
}

/// The hint " continues" is on screen and acknowledged; the model's next word is drawn as a continuation whose own
/// receipt is still pending. Returns the receipt of the shown frame and of the growing one.
fn growing_hint(t: &mut T) -> (crate::Presentation, crate::Presentation) {
    t.read();
    let id = t.last_id();
    t.engine(word(id, " continues"));
    let shown = t.world().presentations[0].clone().unwrap();
    assert_eq!(shown.status(), crate::PresentationStatus::Visible);
    t.world().draw_pending = true;
    t.engine(word(id, " continues tomorrow"));
    let growing = t.world().presentations[0].clone().unwrap();
    assert_eq!(growing.status(), crate::PresentationStatus::Pending);
    (shown, growing)
}

/// The hook's own copy of what the loop published: gate and checks, decided without the loop answering.
fn published_gate(t: &T) -> (KeyGate, writepilot_core::keys::PresentationVisibility) {
    let w = t.world();
    (w.gate.clone(), w.presentation_checks.as_ref().unwrap().visibility_for(1, w.focus, 7))
}

fn tab_down() -> KeyEvent {
    KeyEvent { scan: SCAN_TAB, down: true, mods: NO_MODS, numpad: None, own: false }
}

/// A tab (text inside a suggestion, a word boundary for word acceptance) or a
/// no-break space U+00A0 inside a growing hint. The acknowledged frame ends inside the word after the separator
/// ("very", the separator, "c": the engine reports a word on its first token); the next frame completes "cool". The
/// bound goes down to the end of the whole word "very" (4 bytes), so Tab takes "very" and nothing after the separator.
/// (A frame "very" + separator alone is drawn as "very": its lineage length is 4, so the separator never lies inside
/// the confirmed part that way.) Returns the published offered end, the first Tab's decision and the second Tab's decision.
fn bound_over_a_separator(separator: &str) -> (usize, Decision, Decision) {
    let mut t = T::new("An unfinished thought ");
    t.read();
    let id = t.last_id();
    let first = format!("very{separator}c");
    t.engine(word(id, &first));
    let shown = t.world().presentations[0].clone().unwrap();
    assert_eq!(shown.status(), crate::PresentationStatus::Visible);
    t.world().draw_pending = true;
    t.engine(word(id, &format!("very{separator}cool")));
    let growing = t.world().presentations[0].clone().unwrap();
    assert_eq!(growing.status(), crate::PresentationStatus::Pending);
    assert_eq!(growing.visible_len(), Some(first.len()), "the lineage has shown \"very\", the separator and \"c\"");
    let (mut gate, visible) = published_gate(&t);
    let first_tab = gate.decide_with_visibility(tab_down(), t.now, visible);
    gate.decide(KeyEvent { down: false, ..tab_down() }, t.now);
    let second_tab = gate.decide_with_visibility(tab_down(), t.now + 1, visible);
    (visible.offered_end, first_tab, second_tab)
}

#[test]
fn a_tab_after_the_confirmed_word_of_a_growing_hint_is_not_part_of_that_word() {
    let (offered_end, first_tab, second_tab) = bound_over_a_separator("\t");
    assert_eq!(offered_end, 4, "6 bytes \"very\\tc\" on screen round down to the end of \"very\"");
    assert!(matches!(first_tab, Decision::Swallow(Some(Command::AcceptWord { from: 0, to: 4, space: false, .. }))),
        "{first_tab:?}");
    assert_eq!(second_tab, Decision::Pass, "nothing after the tab is on screen as a whole word");
}

#[test]
fn a_no_break_space_after_the_confirmed_word_of_a_growing_hint_is_not_part_of_that_word() {
    assert_eq!("very\u{a0}c".len(), 7, "U+00A0 is two bytes in UTF-8");
    let (offered_end, first_tab, second_tab) = bound_over_a_separator("\u{a0}");
    assert_eq!(offered_end, 4, "7 bytes (\"very\", U+00A0, \"c\") on screen round down to the end of \"very\"");
    assert!(matches!(first_tab, Decision::Swallow(Some(Command::AcceptWord { from: 0, to: 4, space: false, .. }))),
        "{first_tab:?}");
    assert_eq!(second_tab, Decision::Pass, "nothing after the no-break space is on screen as a whole word");
}

#[test]
fn word_content_ends_stop_at_a_tab_a_no_break_space_and_a_line_break() {
    assert_eq!(super::word_content_ends("very\tcool"), vec![4, 9]);
    assert_eq!(super::word_content_ends("very\u{a0}cool"), vec![4, 10]);
    assert_eq!(super::word_content_ends("very\ncool"), vec![4, 9]);
    assert_eq!(super::word_content_ends("very\t"), vec![4]);
    assert_eq!(super::word_content_ends(" very\u{a0}\tcool"), vec![5, 12]);
}

#[test]
fn the_bound_is_the_end_of_the_last_word_of_the_frame_on_screen_and_nothing_past_it_is_taken() {
    let mut t = T::new("An unfinished thought");
    let _ = growing_hint(&mut t);
    let (mut gate, visible) = published_gate(&t);
    assert!(visible.offered);
    assert_eq!(visible.offered_end, " continues".len(), "the bound is where the acknowledged frame's text ends");
    let offer = gate.snapshot().offered.clone().unwrap();
    assert_eq!((offer.start, offer.end), (0, " continues tomorrow".len()), "the offer itself is the whole new frame");
    assert!(matches!(gate.decide_with_visibility(tab_down(), t.now, visible),
        Decision::Swallow(Some(Command::AcceptWord { from: 0, to: 10, space: false, .. }))));
    gate.decide(KeyEvent { down: false, ..tab_down() }, t.now);
    assert_eq!(gate.decide_with_visibility(tab_down(), t.now + 1, visible), Decision::Pass,
        "\" tomorrow\" is not on screen yet: the second Tab goes to the application");
    let (mut all, visible) = published_gate(&t);
    let above_tab = KeyEvent { scan: writepilot_core::keys::SCAN_ABOVE_TAB, ..tab_down() };
    assert!(matches!(all.decide_with_visibility(above_tab, t.now, visible),
        Decision::Swallow(Some(Command::AcceptAll { from: 0, to: 10, .. }))), "accept-all takes exactly the shown part");
}

#[test]
fn a_frame_superseded_during_its_paint_and_then_acknowledged_moves_the_bound_and_a_skipped_one_does_not() {
    for painted in [true, false] {
        let mut t = T::new("An unfinished thought");
        let (_, growing) = growing_hint(&mut t);
        let id = t.last_id();
        if painted {
            // The renderer commits the pixels; the next word supersedes the frame before its acknowledgement.
            assert!(growing.paint_hint(true, || Ok::<(), ()>(())).unwrap().is_ok());
        }
        t.engine(word(id, " continues tomorrow morning"));
        assert_eq!(growing.status(), crate::PresentationStatus::Revoked, "superseded frames read as revoked");
        if painted {
            assert!(!growing.skipped_for_continuation(), "its paint happened: the renderer acknowledges it");
            growing.complete(true);
        } else {
            assert!(growing.paint_hint(true, || Ok::<(), ()>(())).is_none(), "a superseded command is not painted");
            assert!(growing.skipped_for_continuation(), "the renderer leaves it unacknowledged");
        }
        let (mut gate, visible) = published_gate(&t);
        assert_eq!(visible.offered_end, if painted { " continues tomorrow".len() } else { " continues".len() });
        assert!(matches!(gate.decide_with_visibility(tab_down(), t.now, visible),
            Decision::Swallow(Some(Command::AcceptWord { to: 10, .. }))));
        gate.decide(KeyEvent { down: false, ..tab_down() }, t.now);
        let second = gate.decide_with_visibility(tab_down(), t.now + 1, visible);
        if painted {
            assert!(matches!(second, Decision::Swallow(Some(Command::AcceptWord { from: 10, to: 19, .. }))), "{second:?}");
            gate.decide(KeyEvent { down: false, ..tab_down() }, t.now + 1);
            assert_eq!(gate.decide_with_visibility(tab_down(), t.now + 2, visible), Decision::Pass);
        } else {
            assert_eq!(second, Decision::Pass);
        }
    }
}

#[test]
fn nothing_unseen_becomes_acceptable_when_the_frame_cannot_continue_the_one_on_screen() {
    // Each case ends with the newest frame pending; the word on screen before it must not carry over.
    for case in ["hidden", "moved caret", "not a prefix", "failed paint", "other target", "window moving"] {
        let mut t = T::new("An unfinished thought");
        t.read();
        let id = t.last_id();
        t.engine(word(id, " continues"));
        assert_eq!(t.world().presentations[0].as_ref().unwrap().status(), crate::PresentationStatus::Visible);
        t.world().draw_pending = true;
        match case {
            "hidden" => {
                t.o.run(vec![writepilot_core::suggest::Effect::Hide(writepilot_core::suggest::HideReason::Dismissed)], t.now);
                t.engine(word(id, " continues tomorrow"));
            }
            "moved caret" => {
                t.world().moved = (0, 30);
                t.now += 10;
                t.read();
            }
            "not a prefix" => t.engine(word(id, " carried on")),
            "failed paint" => {
                t.engine(word(id, " continues tomorrow"));
                let growing = t.world().presentations[0].clone().unwrap();
                assert!(growing.paint_hint(true, || Err::<(), ()>(())).unwrap().is_err());
                growing.complete(false);
                t.o.finish();
            }
            "other target" => {
                t.engine(word(id, " continues tomorrow"));
                t.world().focus = 11;
            }
            "window moving" => {
                t.engine(word(id, " continues tomorrow"));
                t.o.on_window_moving(t.now);
            }
            _ => unreachable!(),
        }
        let continued = t.world().continuations;
        let expected = usize::from(matches!(case, "failed paint" | "other target" | "window moving"));
        assert_eq!(continued, expected, "{case}: continuation only where the frame itself still continued");
        if case != "window moving" {
            let latest = t.world().presentations[0].clone().unwrap();
            assert_ne!(latest.status(), crate::PresentationStatus::Visible, "{case}");
        }
        t.now += 20;
        { let d = t.press(SCAN_TAB, NO_MODS); assert!(gate_leaves_tab_untaken(d.clone()), "{d:?}: {}", format!("{case}: Tab goes to the application")); }
        assert!(t.world().inserted.is_empty(), "{case}");
    }
}

#[test]
fn after_a_broken_lineage_the_next_shown_frame_and_its_continuation_give_a_bound_again() {
    let mut t = T::new("An unfinished thought");
    let (_, growing) = growing_hint(&mut t);
    growing.fail();
    t.o.finish();
    let id = t.last_id();
    t.world().draw_pending = false;
    t.engine(word(id, " continues tomorrow morning"));
    let fresh = t.world().presentations[0].clone().unwrap();
    assert_eq!(fresh.status(), crate::PresentationStatus::Visible);
    assert!(!fresh.shares_lineage(&growing), "a continuation of a broken lineage starts a new one");
    t.world().draw_pending = true;
    t.engine(word(id, " continues tomorrow morning at"));
    let (_, visible) = published_gate(&t);
    assert_eq!(visible.offered_end, " continues tomorrow morning".len());
    t.now += 20;
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptWord { to: 10, .. }))));
    assert_eq!(t.world().inserted, vec![" continues".to_string()]);
}

/// With «trailing space» on, the word " continues" ends after the space the next word brings. Tab under the bound of
/// the frame " continues" takes the shown text without that space; the rest follows with the next Tab, and the field
/// ends as with both frames confirmed before the two Tabs. No Tab types a lone space.
#[test]
fn with_trailing_space_tab_under_the_bound_takes_the_shown_word_and_the_field_ends_as_on_the_ordinary_path() {
    let spaced = || writepilot_core::suggest::Settings { trailing_space: true, ..Default::default() };
    let mut bounded = T::with(spaced(), "An unfinished thought");
    let _ = growing_hint(&mut bounded);
    bounded.now += 20;
    assert!(matches!(bounded.press(SCAN_TAB, NO_MODS),
        Decision::Swallow(Some(Command::AcceptWord { from: 0, to: 10, space: false, .. }))));
    assert_eq!(bounded.world().inserted, [" continues"]);
    bounded.world().draw_pending = false;
    bounded.now += 20;
    bounded.read();
    bounded.now += 20;
    assert!(matches!(bounded.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptWord { .. }))));
    bounded.now += 20;
    bounded.read();

    let mut ordinary = T::with(spaced(), "An unfinished thought");
    ordinary.read();
    let id = ordinary.last_id();
    ordinary.engine(word(id, " continues"));
    ordinary.engine(word(id, " continues tomorrow"));
    for _ in 0..2 {
        ordinary.now += 20;
        assert!(matches!(ordinary.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptWord { .. }))));
        ordinary.now += 20;
        ordinary.read();
    }
    let (b, o) = (bounded.world().before.clone(), ordinary.world().before.clone());
    assert_eq!(b, o, "inserted: {:?} vs {:?}", bounded.world().inserted, ordinary.world().inserted);
    assert_eq!(b, "An unfinished thought continues tomorrow ");
    for inserted in [bounded.world().inserted.clone(), ordinary.world().inserted.clone()] {
        assert!(!inserted.iter().any(|text| text.trim().is_empty()), "a lone space was typed: {inserted:?}");
    }
    assert!(!bounded.world().to_app.contains(&SCAN_TAB) && !ordinary.world().to_app.contains(&SCAN_TAB));
}

/// A streamed frame can end inside a word (the engine reports a word on its first token). The bound handed to the
/// hook goes down to the end of the last whole word: Tab never types part of a word.
#[test]
fn a_frame_ending_inside_a_word_gives_tab_only_the_whole_words_before_it() {
    for (shown, expected) in [(" continues tomor", Some(10)), (" contin", None)] {
        let mut t = T::new("An unfinished thought");
        t.read();
        let id = t.last_id();
        t.engine(word(id, shown));
        assert_eq!(t.world().presentations[0].as_ref().unwrap().status(), crate::PresentationStatus::Visible);
        t.world().draw_pending = true;
        t.engine(word(id, " continues tomorrow morning"));
        assert_eq!(t.world().continuations, 1, "{shown}");
        let (_, visible) = published_gate(&t);
        assert_eq!(visible.offered_end, expected.unwrap_or(0), "{shown}: the bound goes down to a whole word");
        t.now += 20;
        let decision = t.press(SCAN_TAB, NO_MODS);
        match expected {
            Some(to) => {
                assert!(matches!(decision, Decision::Swallow(Some(Command::AcceptWord { from: 0, to: got, .. })) if got == to),
                    "{shown}: {decision:?}");
                assert_eq!(t.world().inserted, [" continues"]);
            }
            None => {
                assert_eq!(decision, Decision::Pass, "{shown}: no whole word on screen");
                assert!(t.world().inserted.is_empty());
            }
        }
    }
}

// --- the hint goes while the field scrolls and comes back where the caret stays ---

#[test]
fn wheel_hides_the_hint_before_a_read_and_restores_it_after_the_field_settles() {
    let mut t = T::new("Thanks for the quick");
    t.read();
    t.engine(word(101, " reply"));
    assert_eq!(t.shown().as_deref(), Some(" reply"));
    t.events();

    t.now += 10;
    t.o.on_hook(HookEvent::Scroll { at_ms: t.now }, t.now);
    assert_eq!(t.shown(), None);
    assert_eq!(t.world().at_once, 1);
    assert_eq!(
        t.events().into_iter().filter(|e| matches!(e, RuntimeEvent::SuggestionHidden { .. })).collect::<Vec<_>>(),
        vec![RuntimeEvent::SuggestionHidden { shown_ms: 10, reason: writepilot_core::suggest::HideReason::FieldScrolled }]
    );
    assert!(gate_leaves_tab_untaken(t.world().gate.decide(KeyEvent { scan: SCAN_TAB, down: true, mods: NO_MODS, numpad: None, own: false }, t.now)));

    // Page scrolling carries the field and caret together.
    t.world().moved = (0, 48);
    t.wait(150);
    t.read();
    assert_eq!(t.shown(), None);
    t.o.on_hook(HookEvent::Scroll { at_ms: t.now }, t.now);
    assert_eq!(t.world().at_once, 1);
    let reads = t.world().read_requests;
    t.wait(150);
    assert!(t.world().read_requests > reads);
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" reply"));
    assert_eq!(t.world().view.as_ref().unwrap().caret, Some(Rect { x: 260, y: 248, w: 1, h: 16 }));
    assert_eq!(t.world().suggests.len(), 1);
}

#[test]
fn wheel_without_a_visible_hint_leaves_the_model_request_running() {
    let mut t = T::new("Thanks for the quick");
    t.read();
    assert_eq!(t.last_id(), 101);
    assert_eq!(t.shown(), None);
    let wake = t.o.next_wake();
    t.events();

    t.o.on_hook(HookEvent::Scroll { at_ms: t.now }, t.now);

    assert_eq!(t.events(), vec![]);
    assert_eq!(t.world().at_once, 0);
    assert_eq!(t.o.next_wake(), wake);
    assert_eq!(t.world().cancels, Vec::<u64>::new());
    t.engine(word(101, " reply"));
    assert_eq!(t.shown().as_deref(), Some(" reply"));
}

#[test]
fn a_scroll_hides_the_hint_at_once_and_it_comes_back_where_the_caret_settles() {
    let mut t = T::new("Thanks for the quick");
    t.read();
    t.engine(word(101, " reply"));
    assert_eq!(t.shown().as_deref(), Some(" reply"));
    let caret = |t: &T| t.world().view.as_ref().map(|f| f.caret.unwrap());
    assert_eq!(caret(&t), Some(Rect { x: 260, y: 200, w: 1, h: 16 }));
    t.events();

    // the wheel scrolls the text down by three lines: the same text, the caret elsewhere on screen
    t.world().scrolled = (0, 48);
    t.now += 150;
    t.read();
    assert_eq!(t.shown(), None, "hidden, not carried to the new caret");
    assert_eq!(t.world().at_once, 1, "at once, without a fade-out at the old place");
    assert_eq!(
        t.events().into_iter().filter(|e| matches!(e, RuntimeEvent::SuggestionHidden { .. })).collect::<Vec<_>>(),
        vec![RuntimeEvent::SuggestionHidden { shown_ms: 150, reason: writepilot_core::suggest::HideReason::FieldScrolled }]
    );
    assert!(gate_leaves_tab_untaken(t.world().gate.decide(KeyEvent { scan: SCAN_TAB, down: true, mods: NO_MODS, numpad: None, own: false }, t.now)));

    // the scrolling goes on in jerks: each new place restarts the wait
    t.world().scrolled = (0, 96);
    t.now += 150;
    t.read();
    assert_eq!(t.shown(), None);
    t.now += 150;
    t.read();
    assert_eq!(t.shown(), None, "150 ms at one place is not yet steady");

    // the settling time ends: the field is read once more and the same suggestion stands at the caret
    let reads = t.world().read_requests;
    assert_eq!(t.o.next_wake(), Some(t.now + 150));
    t.wait(150);
    assert!(t.world().read_requests > reads, "the end of the wait asks for a reading");
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" reply"));
    assert_eq!(caret(&t), Some(Rect { x: 260, y: 296, w: 1, h: 16 }));
    assert_eq!(t.world().suggests.len(), 1, "the engine is not asked again");
}

#[test]
fn a_hint_scrolled_out_of_the_field_waits_until_the_caret_is_inside_again() {
    let mut t = T::new("Thanks for the quick");
    t.read();
    t.engine(word(101, " reply"));
    assert_eq!(t.shown().as_deref(), Some(" reply"));

    // the caret's line is scrolled above the field's top (the field starts at y = 190)
    t.world().scrolled = (0, -120);
    t.now += 150;
    t.read();
    assert_eq!(t.shown(), None);
    for _ in 0..4 {
        t.wait(150);
        t.read();
        assert_eq!(t.shown(), None, "steady, but outside the field: nothing is drawn over the field's edge");
    }

    // scrolled back into view: drawn after the settling time
    t.world().scrolled = (0, -16);
    t.now += 150;
    t.read();
    assert_eq!(t.shown(), None);
    t.wait(300);
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" reply"));
}

#[test]
fn a_shift_of_one_pixel_is_not_a_scroll_and_typing_ends_a_scroll_at_once() {
    let mut t = T::new("Thanks for the quick");
    t.read();
    t.engine(word(101, " reply"));
    assert_eq!(t.shown().as_deref(), Some(" reply"));
    // the reader's rounding (below 3 logical px at 144 dpi): the hint stays
    t.world().scrolled = (0, 1);
    t.now += 150;
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" reply"));
    assert_eq!(t.world().at_once, 0);

    t.world().scrolled = (0, -48);
    t.now += 150;
    t.read();
    assert_eq!(t.shown(), None);
    // a typed letter that continues the suggestion: the ordinary typing path draws at once, no settling wait
    t.type_text(" ");
    assert_eq!(t.shown().as_deref(), Some("reply"));
}

#[test]
fn the_reading_after_a_window_move_is_not_taken_for_a_scroll() {
    let mut t = T::new("Thanks for the quick");
    t.read();
    t.engine(word(101, " reply"));
    t.o.on_window_moving(t.now);
    t.world().moved = (40, 60);
    t.now += 50;
    t.read();
    t.world().moved = (160, 120);
    t.o.on_window_moved(t.now);
    t.now += 30;
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" reply"), "drawn at once where the window is now");
}

// --- inside the text a hint comes only after typing at that place ---

fn inside_settings() -> Settings {
    Settings {
        suggest: writepilot_core::suggest::Settings { complete_inside: true, ..Default::default() },
        ..Settings::default()
    }
}

/// The caret put inside "Call me when you can" by the mouse: the same text, no key.
fn click_inside(t: &mut T) {
    let mut w = t.world();
    w.before = "Call me when".into();
    w.after = " you can".into();
}

#[test]
fn a_click_inside_the_text_draws_no_hint_until_the_user_types_there() {
    let mut t = T::new("Call me when you can");
    t.o.apply(inside_settings(), t.now);
    t.read();
    let id = t.last_id();
    t.engine(done(id, " tomorrow"));
    assert_eq!(t.shown().as_deref(), Some(" tomorrow"));
    let asked = t.world().suggests.len();

    t.now += 2_000;
    click_inside(&mut t);
    t.read();
    assert_eq!(t.shown(), None);
    for _ in 0..30 { t.wait(150); t.read(); }
    assert_eq!(t.world().suggests.len(), asked, "nothing is asked for the place of the click");
    assert_eq!(t.shown(), None, "nothing is drawn, not after 2.5 s either");
    assert_eq!(t.o.suggester.silence(), Some(writepilot_core::suggest::Silence::NotTypedHere));
    assert_eq!(t.world().gate.decide(KeyEvent { scan: SCAN_TAB, down: true, mods: NO_MODS, numpad: None, own: false }, t.now), Decision::Pass);

    // typing there: the hint for the typed text comes at once
    t.type_text(" I");
    let id = t.last_id();
    t.engine(done(id, " am free"));
    assert_eq!(t.shown().as_deref(), Some(" am free"));
}

#[test]
fn an_arrow_inside_the_text_draws_no_hint_and_the_end_of_a_line_needs_no_typing() {
    // the caret moved by a key (an arrow): nothing typed there either
    let mut t = T::new("Call me when you can");
    t.o.apply(inside_settings(), t.now);
    t.read();
    let asked = t.world().suggests.len();
    t.now += 2_000;
    t.press(0x4B, NO_MODS);
    click_inside(&mut t);
    t.now += 20;
    t.read();
    for _ in 0..5 { t.wait(150); t.read(); }
    let asked_now = t.world().suggests.len();
    assert_eq!((asked_now, t.shown()), (asked, None));

    // a click at the end of a line: not inside the text
    let mut t = T::new("Call me when you can");
    t.o.apply(inside_settings(), t.now);
    t.read();
    t.now += 2_000;
    {
        let mut w = t.world();
        w.before = "Call me".into();
        w.after = "\nwhen you can".into();
    }
    t.read();
    let id = t.last_id();
    t.engine(done(id, " back"));
    assert_eq!(t.shown().as_deref(), Some(" back"));
}

/// A click inside the misspelled «Isseus» shows only its
/// fix, and `Tab` replaces the whole word: `Delete` for the letters after the caret, `Backspace` for those before it.
#[test]
fn tab_replaces_the_whole_misspelled_word_the_caret_was_clicked_into() {
    let mut t = T::new("We talked about the isseus and");
    t.o.apply(inside_settings(), t.now);
    t.o.set_speller(Arc::new(writepilot_core::typo::Speller::builtin()));
    t.read();
    let asked = t.world().suggests.len();
    t.now += 2_000;
    {
        let mut w = t.world();
        w.before = "We talked about the iss".into();
        w.after = "eus and".into();
    }
    t.read();
    assert!(t.world().fix.as_ref().is_some_and(|(typed, fix)| typed == "isseus" && fix == "issues"), "{:?}", t.world().fix);
    assert_eq!(t.world().suggests.len(), asked, "no continuation is asked for");
    t.world().input_log.clear();
    t.press(SCAN_TAB, NO_MODS);
    let w = t.world();
    assert_eq!((w.before.as_str(), w.after.as_str()), ("We talked about the issues", " and"), "{:?}", w.input_log);
    assert_eq!(w.input_log[..6], ["key:0xe053", "key:0xe053", "key:0xe053", "key:0xe", "key:0xe", "key:0xe"]);
}

#[test]
fn a_field_that_moves_with_its_caret_is_not_taken_for_a_scroll() {
    // a page scrolled or an input growing upward: the field's rectangle goes with the caret, no window-move event
    let mut t = T::new("Thanks for the quick");
    t.read();
    t.engine(word(101, " reply"));
    t.world().moved = (0, -28);
    t.now += 150;
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" reply"));
    assert_eq!(t.world().at_once, 0);
}

#[test]
fn a_deferred_rewrite_dropped_by_a_focus_event_leaves_no_rewrite_mode() {
    // `Ctrl+D` right after a key the field has not shown yet defers the capture
    // (`rewrite_due`); a focus event of the same field in that time dropped the start but left the logic in Rewrite:
    // silent, and `Enter`/`Tab` taken for a window that never opened
    let mut t = T::new("Could you please send");
    select(&mut t, "please send");
    t.now += 10;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    assert!(matches!(t.press(SCAN_D, CTRL), Decision::Swallow(Some(Command::Rewrite))));
    assert!(t.o.suggester.rewrite_open(), "the start waits for the field");
    let seq = reading_of(&mut t.world(), t.now).seq;
    t.now += 5;
    t.o.on_focus_changed(seq + 1, t.now);
    {
        let mut w = t.world();
        w.has_selection = false;
        w.selected = String::new();
    }
    t.now += 10;
    t.read();
    for _ in 0..4 { t.wait(150); t.read(); }
    assert!(!t.events().iter().any(|e| matches!(e, RuntimeEvent::RewriteStarted { .. })), "no window opened");
    assert!(!t.o.suggester.rewrite_open());
    assert_ne!(t.o.suggester.silence(), Some(writepilot_core::suggest::Silence::Rewrite));
    let asked = t.world().suggests.len();
    t.type_text(" me");
    assert!(t.world().suggests.len() > asked, "the field asks for suggestions again");
    t.now += 30;
    assert_eq!(t.press(0x1C, NO_MODS), Decision::Pass, "Enter is the application's");
    t.now += 30;
    assert!(!matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::RewriteAccept { .. }))));
}

#[test]
fn a_caret_line_reaching_past_the_frame_gets_its_hint_back_after_a_wheel() {
    // caret 396..412 against the field 190..400, a caret the field reader accepts
    // (`caret_belongs_to_element`), its middle 404 outside: the hint must come back as it was drawn before the wheel
    let mut t = T::new("Thanks for the quick");
    t.world().scrolled = (0, 196);
    t.read();
    t.engine(word(101, " reply"));
    assert_eq!(t.shown().as_deref(), Some(" reply"), "drawn before the wheel");
    t.now += 10;
    t.o.on_hook(HookEvent::Scroll { at_ms: t.now }, t.now);
    assert_eq!(t.shown(), None);
    for _ in 0..3 { t.wait(150); t.read(); }
    assert_eq!(t.shown().as_deref(), Some(" reply"));
    // a caret wholly below the frame still waits
    t.o.on_hook(HookEvent::Scroll { at_ms: t.now }, t.now);
    t.world().scrolled = (0, 260);
    for _ in 0..6 { t.wait(150); t.read(); }
    assert_eq!(t.shown(), None);
}

#[test]
fn the_force_key_after_a_click_inside_the_text_asks_and_draws() {
    // nothing typed at the place of the click, but the force key asks there
    let mut t = T::new("Call me when you can");
    t.o.apply(inside_settings(), t.now);
    t.read();
    t.now += 2_000;
    click_inside(&mut t);
    t.read();
    t.now += 100;
    t.o.on_hook(HookEvent::Command { snapshot: 0, command: Command::Force }, t.now);
    let id = t.last_id();
    t.now += 80;
    t.engine(done(id, " at last"));
    assert_eq!(t.shown().as_deref(), Some(" at last"));
}

#[test]
fn a_wheel_leaves_a_hint_drawn_in_the_host_field_where_it_is() {
    // a hint in the field itself scrolls with the text; the wheel neither takes it out
    // of the host (its text and height would change) nor hides it
    let mut t = T::new("An unfinished thought");
    t.world().native_preview_available = true;
    t.read();
    t.engine(done(t.last_id(), " continues"));
    assert!(t.world().native_preview_calls > 0);
    let clears = t.world().preview_clears;
    let at_once = t.world().at_once;
    t.events();
    t.now += 10;
    t.o.on_hook(HookEvent::Scroll { at_ms: t.now }, t.now);
    assert_eq!(t.world().preview_clears, clears, "the draft stays in the host field");
    assert_eq!(t.world().at_once, at_once);
    assert!(!t.events().iter().any(|e| matches!(e, RuntimeEvent::SuggestionHidden { .. })));
}

#[test]
fn a_click_is_known_when_the_text_after_the_caret_is_longer_than_the_reader_window() {
    // nothing is drawn at the clicked place until the user types there
    // the reader gives a bounded head of the text after the caret (1000 characters); a click moves that
    // window, so the two readings differ in length although the text did not change
    let window = |text: String| text.chars().take(1_000).collect::<String>();
    let tail = " and more".repeat(400);
    let mut t = T::new("Call me");
    t.o.apply(inside_settings(), t.now);
    t.world().after = window(format!(" when you can{tail}"));
    t.read();
    t.now += 2_000;
    {
        let mut w = t.world();
        w.before = "Call me when".into();
        w.after = window(format!(" you can{tail}"));
    }
    let asked = t.world().suggests.len();
    t.read();
    for _ in 0..30 { t.wait(150); t.read(); }
    // the moved window is a caret gone elsewhere, not typing
    let asked_now = t.world().suggests.len();
    assert_eq!((asked_now, t.shown()), (asked, None), "nothing is asked or drawn at the clicked place");
}

#[test]
fn the_rest_after_tab_waits_while_the_wheel_took_the_caret_out_of_the_field() {
    // Tab and at once two wheel clicks up in a long field; the rest of the
    // suggestion was drawn above the field at a caret scrolled away. It waits like after a scroll instead.
    use writepilot_core::suggest::HideReason;
    let field_scrolled = |events: &[RuntimeEvent]| events.iter().any(|e|
        matches!(e, RuntimeEvent::SuggestionHidden { reason: HideReason::FieldScrolled, .. }));

    // the caret scrolled above the field: hidden until it is back and has stayed put
    let mut t = T::new("Thanks for the quick");
    t.read();
    t.engine(done(t.last_id(), " reply, see you"));
    assert_eq!(t.shown().as_deref(), Some(" reply, see you"));
    t.events();
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptWord { .. }))));
    t.now += 10;
    t.o.on_hook(HookEvent::Scroll { at_ms: t.now }, t.now);
    t.o.on_hook(HookEvent::Scroll { at_ms: t.now }, t.now);
    t.world().scrolled = (0, -260);
    t.read();
    for _ in 0..6 { t.wait(150); t.read(); }
    assert_eq!(t.world().inserted, [" reply,"], "the word went in");
    assert_eq!(t.shown(), None, "not drawn at the caret scrolled away");
    assert!(t.o.suggester.keys().offered.is_none(), "hidden, the rest takes no Tab");
    t.world().scrolled = (0, 0);
    t.read();
    assert_eq!(t.shown(), None, "the caret has not stayed put yet");
    for _ in 0..3 { t.wait(150); t.read(); }
    assert_eq!(t.shown().as_deref(), Some(" see you"));

    // the wheel turned but the field still shows the caret: hidden at once all the same, back after the settle time
    let mut t = T::new("Thanks for the quick");
    t.read();
    t.engine(done(t.last_id(), " reply, see you"));
    t.events();
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptWord { .. }))));
    t.now += 10;
    t.o.on_hook(HookEvent::Scroll { at_ms: t.now }, t.now);
    t.read();
    assert_eq!(t.shown(), None);
    assert!(field_scrolled(&t.events()));
    for _ in 0..3 { t.wait(150); t.read(); }
    assert_eq!(t.shown().as_deref(), Some(" see you"));

    // without the wheel the rest is drawn as soon as the word lands
    let mut t = T::new("Thanks for the quick");
    t.read();
    t.engine(done(t.last_id(), " reply, see you"));
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AcceptWord { .. }))));
    t.read();
    assert_eq!(t.shown().as_deref(), Some(" see you"));
}

// --- Tab right after typing waits for the suggestion ---

#[test]
fn tab_before_the_suggestion_waits_and_takes_its_first_word_once_it_is_on_screen() {
    let mut t = T::new("Thanks for the");
    t.read();
    let id = t.last_id();
    t.now += 40;
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AwaitHint { .. }))));
    assert!(!t.world().to_app.contains(&SCAN_TAB), "the key waits, the application does not get it");
    t.now += 120;
    t.engine(done(id, " quick reply"));
    t.o.pump_accept(t.now);
    assert_eq!(t.world().inserted, [" quick"], "the first word, as an ordinary Tab would take it");
    assert!(!t.world().to_app.contains(&SCAN_TAB));
}

#[test]
fn a_waiting_tab_takes_the_word_only_after_the_frame_is_acknowledged() {
    let mut t = T::new("Thanks for the");
    t.read();
    let id = t.last_id();
    t.world().draw_pending = true;
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AwaitHint { .. }))));
    t.now += 100;
    t.engine(done(id, " quick reply"));
    assert!(t.world().inserted.is_empty(), "the frame is not on screen yet");
    assert!(!t.world().to_app.contains(&SCAN_TAB), "and the key still waits: the suggestion is being drawn");
    t.world().draw_pending = false;
    t.now += 30;
    t.render_if_ready();
    t.o.pump_accept(t.now);
    assert_eq!(t.world().inserted, [" quick"]);
}

#[test]
fn a_waiting_tab_goes_to_the_application_when_no_suggestion_comes_in_time() {
    let mut t = T::new("Thanks for the");
    t.read();
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AwaitHint { .. }))));
    t.wait(crate::orchestrator::AWAIT_HINT_MS - 1);
    assert!(!t.world().to_app.contains(&SCAN_TAB));
    t.wait(1);
    assert_eq!(t.world().to_app, [SCAN_TAB], "the deadline gives the key back");
    assert!(t.world().inserted.is_empty());
}

#[test]
fn a_waiting_tab_goes_back_at_once_when_the_reply_is_empty() {
    let mut t = T::new("Thanks for the");
    t.read();
    let id = t.last_id();
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AwaitHint { .. }))));
    t.now += 60;
    t.engine(done(id, ""));
    assert_eq!(t.world().to_app, [SCAN_TAB], "nothing is coming: no wait to the deadline");
    assert!(t.world().inserted.is_empty());
}

#[test]
fn tab_with_no_typing_and_no_question_to_the_model_is_the_applications_at_once() {
    let mut t = T::new("Thanks for the");
    t.read();
    let id = t.last_id();
    t.engine(done(id, ""));
    t.now += 500;
    t.read();
    assert_eq!(t.press(SCAN_TAB, NO_MODS), Decision::Pass, "navigation between fields stays immediate");
}

/// Nothing of a suggestion is taken by this `Tab`. It went to the application, or it waits for the
/// suggestion still being asked for; then it either takes the first word of a suggestion that comes on screen within
/// the wait or goes back to the application — never a word that was not shown.
fn assert_not_taken(_t: &mut T, d: Decision) {
    assert!(gate_leaves_tab_untaken(d.clone()), "{d:?}");
}

fn gate_leaves_tab_untaken(d: Decision) -> bool {
    matches!(d, Decision::Pass | Decision::Swallow(Some(Command::AwaitHint { .. })))
}

#[test]
fn a_click_while_tab_waits_gives_the_key_back_instead_of_taking_a_word_at_the_new_place() {
    let mut t = T::new("Thanks for the");
    t.read();
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AwaitHint { .. }))));
    {
        let mut w = t.world();
        w.before = "Thanks for".into();
        w.after = " the".into();
    }
    t.now += 50;
    t.read();
    assert_eq!(t.world().to_app, [SCAN_TAB], "the Tab was pressed before the click: it is the application's");
    let id = t.last_id();
    t.engine(done(id, " quick"));
    t.o.pump_accept(t.now);
    assert!(t.world().inserted.is_empty());
}

#[test]
fn a_suggestion_acknowledged_by_the_deadline_still_takes_the_waiting_tab() {
    let mut t = T::new("Thanks for the");
    t.read();
    let id = t.last_id();
    t.world().draw_pending = true;
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AwaitHint { .. }))));
    t.now += 250;
    t.engine(done(id, " quick reply"));
    t.now += 100;
    t.read(); // the periodic re-read keeps the snapshot fresh (a snapshot is good for STALE_MS after its reading)
    // the frame is acknowledged right before the deadline's turn of the loop, which decides first
    for receipt in t.world().presentations.iter().flatten() { receipt.complete(true); }
    t.world().draw_pending = false;
    t.wait(crate::orchestrator::AWAIT_HINT_MS - 350);
    t.o.pump_accept(t.now);
    assert_eq!(t.world().inserted, [" quick"]);
    assert!(!t.world().to_app.contains(&SCAN_TAB));
}

#[test]
fn after_a_click_inside_the_text_tab_does_not_wait_for_a_hint_that_will_not_come() {
    let mut t = T::new("Call me when you can");
    t.o.apply(inside_settings(), t.now);
    t.read();
    let id = t.last_id();
    t.engine(done(id, " tomorrow"));
    t.now += 2_000;
    click_inside(&mut t);
    t.read();
    t.now += 40;
    let decision = t.press(SCAN_TAB, NO_MODS);
    assert!(gate_leaves_tab_untaken(decision.clone()), "{decision:?}");
    assert_eq!(t.world().to_app, [SCAN_TAB], "no hint after a click without typing there: the key is the application's at once");
}

#[test]
fn a_waiting_tab_applies_the_typo_fix_that_the_reading_after_the_key_brings() {
    // Space after "tomorow" and Tab at once; the fix comes with the reading after the Space
    let mut t = T::new("I will see you tomorow");
    t.read();
    t.o.set_speller(Arc::new(writepilot_core::typo::Speller::builtin()));
    t.now += 30;
    assert_eq!(t.press(writepilot_core::keys::SCAN_SPACE, NO_MODS), Decision::Pass);
    t.world().before.push(' ');
    t.now += 30;
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AwaitHint { .. }))));
    t.now += 25;
    t.read();
    assert!(t.world().before.contains("tomorrow"), "the fix went in: {:?}", t.world().before);
    assert!(!t.world().to_app.contains(&SCAN_TAB), "the Tab was the fix's");
    assert!(t.world().accept_lease.is_none(), "the held keys were let go");
}

#[test]
fn a_second_tab_after_one_given_back_at_the_deadline_goes_to_the_application_at_once() {
    // "John" Tab Tab in a form; the first Tab waits and goes back at the deadline, the second one from
    // the hook's queue must not wait again on the snapshot taken before the first (it would be dropped once the first
    // moved the focus, or take a word after a tab in Notepad)
    let mut t = T::new("Thanks for the");
    t.read();
    assert!(matches!(t.press(SCAN_TAB, NO_MODS), Decision::Swallow(Some(Command::AwaitHint { .. }))));
    // a periodic reading during the wait keeps the snapshot fresh while the model is still answering
    t.now += 300;
    t.read();
    t.now += crate::orchestrator::AWAIT_HINT_MS - 300;
    t.o.on_timer(t.now);
    assert_eq!(t.world().to_app, [SCAN_TAB]);
    // the queued second Tab is decided by the hook right after the first went back, before any new reading
    let tab = KeyEvent { scan: SCAN_TAB, down: true, mods: NO_MODS, numpad: None, own: false };
    let now = t.now;
    assert_eq!(t.world().gate.decide(tab, now), Decision::Pass, "the second Tab follows the first to the application");
}

// Quiet mode: a window without a field (a game) gets no re-reads after its keys, and the hook and the
// field reader are told so once; a readable field, an open Rewrite or a shown suggestion keep the ordinary work.

/// The focus is in a window without a field.
fn no_field(t: &mut T) {
    {
        let mut w = t.world();
        w.no_field = true;
        w.unreadable = true;
    }
    t.now += 10;
    t.read();
}

/// A window without a field (a game) in quiet mode: its focus reading and the reading after its first key both found
/// no field.
fn quiet_without_field(t: &mut T) {
    no_field(t);
    t.now += 30;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    no_field(t);
    assert_eq!(t.world().quiet_hook.last(), Some(&true), "quiet once the reading after the key found no field");
}

#[test]
fn a_window_without_a_field_goes_quiet_and_its_keys_are_not_read_until_a_field_comes_back() {
    let mut t = T::new("");
    quiet_without_field(&mut t);
    assert_eq!(t.world().quiet_hook, vec![true]);
    assert_eq!(t.world().quiet_reader, vec![true]);
    let reads = t.world().after_key_reads;
    for _ in 0..5 {
        t.now += 30;
        assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    }
    assert_eq!(t.world().after_key_reads, reads, "no re-read after a key in quiet mode");
    // a readable field (focus came back to an editor) ends it, and keys are read again
    t.world().no_field = false;
    t.world().unreadable = false;
    t.now += 10;
    t.read();
    assert_eq!(t.world().quiet_hook, vec![true, false]);
    assert_eq!(t.world().quiet_reader, vec![true, false]);
    t.now += 30;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    assert_eq!(t.world().after_key_reads, reads + 1);
}

#[test]
fn a_field_that_did_not_read_once_is_not_quiet_and_its_next_key_is_read() {
    let mut t = T::new("Hello");
    t.world().unreadable = true;
    t.now += 10;
    t.read();
    assert!(t.world().quiet_hook.is_empty() && t.world().quiet_reader.is_empty(), "a field that did not read is not quiet");
    let reads = t.world().after_key_reads;
    t.now += 30;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    assert_eq!(t.world().after_key_reads, reads + 1, "the next key reads the field");
}

#[test]
fn leaving_quiet_mode_reaches_the_hook_before_the_reading_asks_for_a_suggestion() {
    let mut t = T::new("");
    quiet_without_field(&mut t);
    assert_eq!(t.world().quiet_hook, vec![true]);
    let asked = t.world().suggests.len();
    {
        let mut w = t.world();
        w.no_field = false;
        w.unreadable = false;
        w.before = "We will meet on Monday".into();
    }
    t.now += 10;
    t.read();
    t.wait(1_000);
    let w = t.world();
    assert_eq!(w.quiet_hook, vec![true, false]);
    assert!(w.suggests.len() > asked, "the field's reading asks for a suggestion");
    assert_eq!(w.quiet_hook_at_suggest[asked], 2, "set_quiet(false) is sent before the first request of the reading");
}

#[test]
fn keys_in_a_window_without_a_field_ask_the_engine_nothing() {
    let mut t = T::new("");
    no_field(&mut t);
    let asked = t.world().suggests.len();
    for c in "hello".chars() {
        t.now += 30;
        assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
        t.world().before.push(c);
        t.now += 25;
        t.read();
    }
    t.wait(1_000);
    assert_eq!(t.world().suggests.len(), asked);
    assert!(t.world().labs.is_empty());
}

#[test]
fn accessibility_off_or_needing_setup_is_not_a_missing_field() {
    for setup in [false, true] {
        let mut t = T::new("");
        {
            let mut w = t.world();
            w.unreadable = true;
            if setup { w.accessibility_setup_needed = true } else { w.accessibility_off = true }
        }
        t.now += 10;
        t.read();
        let reads = t.world().after_key_reads;
        t.now += 30;
        assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
        assert!(t.world().quiet_hook.is_empty() && t.world().quiet_reader.is_empty(), "setup needed: {setup}");
        assert_eq!(t.world().after_key_reads, reads + 1);
    }
}

#[test]
fn a_focus_change_keeps_quiet_mode_until_the_next_reading_decides() {
    let mut t = T::new("");
    quiet_without_field(&mut t);
    let barrier = t.world().seq + 1;
    t.o.on_focus_changed(barrier, t.now);
    t.world().seq = barrier;
    let reads = t.world().after_key_reads;
    t.now += 30;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    assert_eq!(t.world().quiet_hook, vec![true], "the mouse capture is not put back on a focus change");
    assert_eq!(t.world().after_key_reads, reads);
    // another window without a field: still quiet, nothing sent again
    no_field(&mut t);
    assert_eq!(t.world().quiet_hook, vec![true]);
    assert_eq!(t.world().quiet_reader, vec![true]);
    // the next reading of a field decides
    t.world().no_field = false;
    t.world().unreadable = false;
    t.now += 10;
    t.read();
    assert_eq!(t.world().quiet_hook, vec![true, false]);
}

#[test]
fn an_open_rewrite_or_a_shown_suggestion_is_not_quiet_without_a_field() {
    // Ctrl+D opened the Rewrite window; the focus moves into a window the reader cannot read
    let mut t = T::new("Note: ");
    t.read();
    open_rewrite(&mut t, "fix me please now");
    no_field(&mut t);
    assert!(t.o.rewrite.is_some());
    assert!(t.world().quiet_hook.is_empty());
    let reads = t.world().after_key_reads;
    t.now += 30;
    t.o.on_hook(HookEvent::KeyPassed { at_ms: t.now }, t.now);
    assert_eq!(t.world().after_key_reads, reads + 1);

    // a suggestion on screen when exclusive full screen begins: quiet only once it is gone
    let mut t = T::new("We will meet on Monday");
    t.read();
    let id = t.last_id();
    t.engine(done(id, " morning at ten"));
    assert!(t.shown().is_some());
    t.world().fullscreen = true;
    t.wait(super::FULLSCREEN_POLL_MS);
    assert!(t.shown().is_some());
    assert!(t.world().quiet_hook.is_empty(), "nothing goes quiet while the suggestion is on screen");
    let barrier = t.world().seq + 1;
    t.o.on_focus_changed(barrier, t.now);
    assert!(t.shown().is_none());
    assert_eq!(t.world().quiet_hook, vec![true]);
}

#[test]
fn exclusive_full_screen_is_quiet_over_a_readable_field_and_its_end_returns_the_ordinary_work() {
    let mut t = T::new("Hello");
    t.read();
    t.wait(super::FULLSCREEN_POLL_MS);
    assert!(t.world().quiet_hook.is_empty(), "a readable field is not quiet");
    assert!(t.world().suggests.is_empty() && t.shown().is_none(), "nothing is shown or asked");
    t.world().fullscreen = true;
    t.wait(super::FULLSCREEN_POLL_MS);
    assert_eq!(t.world().quiet_hook, vec![true]);
    assert_eq!(t.world().quiet_reader, vec![true]);
    let reads = t.world().after_key_reads;
    t.now += 30;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    assert_eq!(t.world().after_key_reads, reads);
    // polled again only after a second
    t.world().fullscreen = false;
    t.wait(super::FULLSCREEN_POLL_MS / 2);
    assert_eq!(t.world().quiet_hook, vec![true]);
    let requests = t.world().read_requests;
    t.wait(super::FULLSCREEN_POLL_MS);
    assert_eq!(t.world().quiet_hook, vec![true, false]);
    assert_eq!(t.world().quiet_reader, vec![true, false]);
    assert!(t.world().read_requests > requests, "the field is read as it is after full screen");
}

#[test]
fn a_key_racing_the_focus_reading_in_quiet_mode_does_not_keep_the_toggles_from_the_hook() {
    // a game: quiet; Alt+Tab back into it, the reading of the new focus starts, then the player presses a key before
    // that reading comes. No reading is asked after the key in quiet mode, so the focus reading itself has to give the
    // hook the snapshot of a window without a field: the toggles stay ours.
    let mut t = T::new("");
    quiet_without_field(&mut t);
    let barrier = t.world().seq + 1;
    t.o.on_focus_changed(barrier, t.now);
    t.world().seq = barrier;
    t.now += 10;
    let started = t.now;
    t.now += 15;
    let reads = t.world().read_requests;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    t.now += 10;
    let r = reading_of(&mut t.world(), started);
    t.o.on_reading(r, t.now);
    t.render_if_ready();
    assert_eq!(t.world().read_requests, reads, "no reading is asked for the key in quiet mode");
    t.now += 30;
    assert_eq!(
        t.press(writepilot_core::keys::SCAN_ABOVE_TAB, writepilot_core::keys::CTRL_ALT),
        Decision::Swallow(Some(Command::ToggleApp)),
        "Ctrl+Alt+` is ours in the window without a field"
    );
}

#[test]
fn a_key_typed_in_quiet_mode_before_a_field_reading_is_read_after_quiet_mode_ends() {
    // quiet; the focus goes to an editor and the user types before the reading of it comes: the reading does not show
    // the key, so the hook gets no snapshot from it, and a reading after the key is asked (none was asked in quiet mode)
    let mut t = T::new("");
    quiet_without_field(&mut t);
    let barrier = t.world().seq + 1;
    t.o.on_focus_changed(barrier, t.now);
    t.world().seq = barrier;
    {
        let mut w = t.world();
        w.no_field = false;
        w.unreadable = false;
        w.before = "Hello".into();
    }
    t.now += 10;
    let started = t.now;
    t.now += 15;
    let after_key = t.world().after_key_reads;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    assert_eq!(t.world().after_key_reads, after_key, "still quiet at the key");
    let published = t.world().published;
    t.now += 10;
    let r = reading_of(&mut t.world(), started);
    t.o.on_reading(r, t.now);
    t.render_if_ready();
    assert_eq!(t.world().quiet_hook, vec![true, false]);
    assert_eq!(t.world().after_key_reads, after_key + 1, "the key is read once quiet mode is over");
    assert_eq!(t.world().published, published, "a reading from before the key gives the hook no snapshot");
    t.world().before.push('a');
    t.now += 25;
    t.read();
    assert!(t.world().published > published, "the reading after the key does");
}

// The verdict "no field" holds only once a reading taken after a key says it too: the
// reading on a focus change can say so of a field that is there (an Electron window clicked into).

#[test]
fn a_focus_reading_without_a_field_is_not_quiet_until_a_reading_after_a_key_and_a_field_found_by_it_gets_a_hint() {
    let mut t = T::new("");
    no_field(&mut t);
    assert!(t.world().quiet_hook.is_empty() && t.world().quiet_reader.is_empty(), "one focus reading is not quiet yet");
    let reads = t.world().after_key_reads;
    t.now += 30;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    assert_eq!(t.world().after_key_reads, reads + 1, "the key is read as outside quiet mode");
    // the reading after the key finds the field the focus reading missed
    {
        let mut w = t.world();
        w.no_field = false;
        w.unreadable = false;
        w.before = "We will meet on Monday".into();
    }
    t.now += 25;
    t.read();
    assert!(t.world().quiet_hook.is_empty() && t.world().quiet_reader.is_empty(), "the field is there: never quiet");
    let id = t.last_id();
    t.engine(done(id, " morning at ten"));
    assert!(t.shown().is_some(), "the field gets its suggestion");
    t.now += 30;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    assert_eq!(t.world().after_key_reads, reads + 2, "its keys are read");
}

#[test]
fn a_window_without_a_field_goes_quiet_once_a_reading_after_a_key_says_so_too() {
    let mut t = T::new("");
    no_field(&mut t);
    assert!(t.world().quiet_hook.is_empty());
    let reads = t.world().after_key_reads;
    t.now += 30;
    let key = t.now;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    assert_eq!(t.world().after_key_reads, reads + 1);
    // a reading taken before the key confirms nothing
    t.now += 10;
    let r = reading_of(&mut t.world(), key - 5);
    t.o.on_reading(r, t.now);
    t.render_if_ready();
    assert!(t.world().quiet_hook.is_empty(), "a reading from before the key is not the reading after it");
    // the reading after the key: still no field, so quiet
    no_field(&mut t);
    assert_eq!(t.world().quiet_hook, vec![true]);
    assert_eq!(t.world().quiet_reader, vec![true]);
    let reads = t.world().after_key_reads;
    for _ in 0..5 {
        t.now += 30;
        assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    }
    assert_eq!(t.world().after_key_reads, reads, "no re-read after a key in quiet mode");
    // the same window read again (a focus change inside it) stays quiet
    no_field(&mut t);
    assert_eq!(t.world().quiet_hook, vec![true]);
    // another window without a field is not quiet on its focus reading alone; its first key is read and confirms it
    t.world().focus += 1;
    no_field(&mut t);
    assert_eq!(t.world().quiet_hook, vec![true, false]);
    let reads = t.world().after_key_reads;
    t.now += 30;
    assert_eq!(t.press(SCAN_LETTER, NO_MODS), Decision::Pass);
    assert_eq!(t.world().after_key_reads, reads + 1);
    no_field(&mut t);
    assert_eq!(t.world().quiet_hook, vec![true, false, true]);
}

/// `Esc` pressed in the application over the open Rewrite window, answered as the window answers it while its strip
/// shows the actions: with its «Close» (the window decides between going back and closing).
fn esc_closes(t: &mut T) -> Decision {
    let session = t.o.rewrite.as_ref().map(|s| s.id);
    let decision = t.press(SCAN_ESC, NO_MODS);
    if let (Some(session), Decision::Swallow(Some(Command::RewriteCancel { .. }))) = (session, &decision) {
        t.o.rewrite_cancel_for(session, t.now);
    }
    decision
}

/// Win+Shift+S or Print Screen, then the snip overlay takes the focus and gives it back.
fn snip_and_return(t: &mut T, print_screen: bool) {
    if print_screen {
        assert_eq!(t.press(0xE037, NO_MODS), Decision::Pass);
    } else {
        assert_eq!(t.press(0xE05B, NO_MODS), Decision::Pass);
        assert_eq!(t.press(0x2a, Mods { win: true, ..NO_MODS }), Decision::Pass);
        assert_eq!(t.press(0x1f, Mods { win: true, shift: true, ..NO_MODS }), Decision::Pass);
    }
    t.wait(1);
    let barrier = t.world().seq + 1;
    t.o.on_focus_changed(barrier, t.now);
    t.world().seq = barrier;
    t.now += 3000;
    t.read();
}

#[test]
fn a_screen_snip_keeps_the_hint_and_asks_the_engine_nothing() {
    for print_screen in [false, true] {
        let mut t = T::new("An unfinished thought");
        t.world().source_lease = writepilot_field::SourceLease::new(|| true);
        t.read();
        t.engine(word(t.last_id(), " continues tomorrow"));
        let requests = t.world().suggests.len();
        snip_and_return(&mut t, print_screen);
        let events = t.events();
        assert!(events.iter().any(|e| matches!(e, RuntimeEvent::SuggestionMemory { restored: true, .. })),
            "print_screen {print_screen}: {events:?}");
        assert_eq!(t.shown().as_deref(), Some(" continues tomorrow"), "print_screen {print_screen}");
        assert_eq!(t.world().suggests.len(), requests, "no request with a context built again");
    }
}

#[test]
fn a_screen_snip_with_clipboard_context_keeps_the_hint_and_takes_new_clipboard_text_next() {
    // clipboard after the snip: an image (nothing read), then text copied meanwhile
    for text in [None, Some("Room 4, Friday")] {
        let mut t = T::full(with_screen(), "An unfinished thought", Vec::new());
        t.world().source_lease = writepilot_field::SourceLease::new(|| true);
        t.read();
        t.engine(word(t.last_id(), " continues tomorrow"));
        let reads = t.world().clipboard_reads.len();
        let requests = t.world().suggests.len();
        snip_and_return(&mut t, false);
        assert_eq!(t.world().clipboard_reads.len(), reads + 1, "the clipboard is read again on return");
        if let Some(text) = text {
            let key = t.world().clipboard_reads.last().unwrap().clone();
            t.o.on_clipboard(key, text, crate::ClipboardFlags::default(), t.now);
        }
        assert_eq!(t.shown().as_deref(), Some(" continues tomorrow"), "clipboard {text:?}");
        assert_eq!(t.world().suggests.len(), requests, "clipboard {text:?}");
        // a word off the hint: the hint goes and a new request is made
        t.type_text(" xyz ");
        assert!(t.world().suggests.len() > requests, "clipboard {text:?}");
        if let Some(text) = text {
            let stable = t.world().stables.last().cloned().unwrap();
            assert!(stable.contains(text), "the next request carries the new clipboard text: {stable:?}");
        }
    }
}
