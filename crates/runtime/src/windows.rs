//! The real backends on Windows: `writepilot_hook::Hook`, `writepilot_field::FieldReader`, the engine client, the
//! replacement of `writepilot_replace`, the screen and clipboard of `writepilot_screen`, the power state and the
//! personalization store under DPAPI. The suggestion window comes from the caller (`crates/overlay`) through
//! [`SuggestionView`].

use std::path::PathBuf;
use std::sync::{Arc, atomic::{AtomicBool,AtomicU8,Ordering}};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use writepilot_core::hardware::Power;
use writepilot_core::keys::{Chord, KeySnapshot, RewriteSource};
use writepilot_core::protocol::Outcome;
use writepilot_core::supervisor::Event;
use writepilot_replace::Confirmation;
use writepilot_engine::client::{Client, ClientConfig};
use writepilot_field::{FieldEvent, FieldReader, Target};
use writepilot_hook::{Hook, InputError};
use writepilot_screen::{
    Recognizer, keyboard_languages, read_clipboard, set_thread_per_monitor_v2,
};

use crate::{
    Capture, CloudThreads, ContextSource, DataStore, Engine, EngineStatus, Feed, FieldKey,
    FieldSource, Input, KeyHook, PowerSource, Rect, Refusal, ReplaceOutcome, Runtime, RuntimeEvent,
    Services, Settings, SqlStore, SuggestionView, spawn,
};
use crate::deadline::{Deadline, Late};

/// Longest the loop waits for the application to give the text to rewrite (the field reader waits 2 s for UI
/// Automation).
const CAPTURE_DEADLINE: Duration = Duration::from_secs(3);
/// Longest the loop waits for a replacement: a few readings of the field, the typing and the confirmation, which
/// itself waits up to 2 s for the field to settle.
const REPLACE_DEADLINE: Duration = Duration::from_secs(10);

/// The hook, and Rewrite's capture and replacement in a thread of their own with a deadline: an
/// application that does not answer UI Automation does not hold the loop and the suggestions in other applications.
pub struct WinHook {
    acceptance: crate::acceptance::AcceptanceWorker,
    hook: Arc<Hook>,
    rewrite: Deadline,
    /// The user's keys held while the double-space period goes in ([`KeyHook::hold_keys`]).
    held: Option<writepilot_hook::KeyboardDelayGuard>,
    preview: writepilot_replace::preview::Controller,
    preview_enabled: bool,
    preview_barrier_registered:bool,
    preview_generation: u64,
    preview_frame: Option<(Target, String, String, crate::Presentation)>,
    reservation_frame: Option<ReservationFrame>,
    reservation_failed: Option<(Target,String)>,
    preview_was_busy:bool,
    restart_feed:Option<Feed>,
    awaiting_capture:bool,
    last_capture_retry:Option<Instant>,
    admission_after_ms:u64,
    preview_clearer:Option<crate::InputClearer>,
    compatibility:Vec<String>,
    /// Quiet mode as last set: a hook started again by [`Self::reacquire_capture`] gets it too.
    quiet:bool,
}

struct ReservationFrame {
    target:Target, before:String, lines:u8,
    live:Arc<AtomicBool>, status:Arc<AtomicU8>, completed:Arc<AtomicBool>,
    ready_read:Option<u64>,
    pending_start:Option<(crate::Reading,Option<crate::InputClearance>)>,
}

impl WinHook {
    fn reacquire_capture(&mut self)->bool {
        if !self.awaiting_capture || writepilot_replace::preview::retirement_pending()
            || self.last_capture_retry.is_some_and(|at|at.elapsed()<Duration::from_millis(200)){return false;}
        self.last_capture_retry=Some(Instant::now());
        match crate::capture_recovery(self.hook.owns_capture(),writepilot_replace::preview::retirement_pending()) {
            crate::CaptureRecovery::Wait=>return false,
            crate::CaptureRecovery::Reuse=>{
                // Watchdog restored our original instance; keep its event relay
                // and rebind native support instead of requesting a duplicate.
                if !self.preview_barrier_registered {self.preview_barrier_registered=self.hook.set_input_barrier(Arc::new(self.preview.clone()));}
                self.preview_enabled=self.preview_barrier_registered && self.preview.bind_hook(&self.hook);
                writepilot_replace::preview::observe_hook_ready(self.preview_enabled);
                self.awaiting_capture=false;self.admission_after_ms=writepilot_hook::now_ms();return true;
            },
            crate::CaptureRecovery::Start=>{},
        }
        let Some(feed)=self.restart_feed.clone() else{return false;};
        let (hook,events)=Hook::start();
        if !hook.owns_capture(){return false;}
        let mut fresh=Self::from_hook(Arc::new(hook));
        fresh.restart_feed=Some(feed.clone());
        fresh.set_compatibility(self.compatibility.clone());
        fresh.set_preview_clearer(self.preview_clearer.clone());
        fresh.set_quiet(self.quiet);
        let old=std::mem::replace(self,fresh);drop(old);
        relay_hook_events(feed,events);true
    }
    fn queue_reservation_when_cleared(&mut self) {
        let Some(frame)=self.reservation_frame.as_mut() else{return;};
        let Some((reading,clearance))=frame.pending_start.as_ref() else{return;};
        let status=clearance.as_ref().map(|c|c.status()).unwrap_or(crate::InputClearanceStatus::Cleared);
        match status {
            crate::InputClearanceStatus::Pending=>return,
            crate::InputClearanceStatus::Failed=>{
                frame.pending_start=None;
                frame.status.store(2,Ordering::Release); frame.completed.store(true,Ordering::Release);
                self.reservation_failed=Some((frame.target.clone(),frame.before.clone()));
                return;
            }
            crate::InputClearanceStatus::Cleared=>{},
        }
        let reading=reading.clone(); frame.pending_start=None;
        let staged=frame.live.clone(); let alive=frame.live.clone(); let ready=frame.status.clone(); let completion=frame.completed.clone();
        frame.status.store(0,Ordering::Release);
        if !self.preview.reserve(&reading,frame.lines,Arc::new(move||staged.load(Ordering::Acquire)),Arc::new(move|ok|{
            if alive.load(Ordering::Acquire) {ready.store(if ok{1}else{2},Ordering::Release);completion.store(true,Ordering::Release);}
        })) {
            frame.status.store(2,Ordering::Release); frame.completed.store(true,Ordering::Release);
            self.reservation_failed=Some((frame.target.clone(),frame.before.clone()));
        }
    }
}

fn late_reason(late: Late) -> String {
    match late {
        Late::Busy => "the application has not answered the previous Rewrite yet".into(),
        Late::TimedOut => "the application did not answer in time".into(),
    }
}

/// The hook compares the full UI Automation runtime ID of the focused element; the field reader hands out only its
/// hash (`Target::element`). With an empty ID the hook refuses every input with «target has no UI Automation element
/// identity», which the loop reports as [`RuntimeEvent::InputFailed`].
fn hook_target(t: &Target) -> writepilot_hook::Target {
    writepilot_hook::Target {
        foreground: t.foreground,
        focus: t.focus,
        pid: t.pid,
        element_id: t.element_id.clone(),
    }
}

impl KeyHook for WinHook {
    fn preview_blocks_presentation(&self,reading:&crate::Reading)->bool {
        self.preview.retained_busy() || self.preview.blocks_presentation(reading) || self.reservation_frame.as_ref().is_some_and(|frame|
            frame.target==reading.target && frame.before==writepilot_replace::preview::canonical(&reading.field.before)
                && (matches!(frame.status.load(Ordering::Acquire),0|3)
                    || (frame.status.load(Ordering::Acquire)==1 && frame.ready_read.is_none())))
    }
    fn preview_status(&self)->Option<crate::NativePreviewStatus> {
        let d=writepilot_replace::preview::diagnostics();
        let frame=self.reservation_frame.as_ref();
        Some(crate::NativePreviewStatus {
            reservation_phase:frame.map_or(255,|f|f.status.load(Ordering::Acquire)),
            lines:frame.map_or(0,|f|f.lines),fresh_read:frame.is_some_and(|f|f.ready_read.is_some()),
            active:writepilot_hook::InputBarrier::active(&self.preview),
            clearing:writepilot_hook::InputBarrier::clearing(&self.preview),
            helper_ready:d.helper_ready,parent_phase:d.parent_phase,show_gate:d.show_gate,
            source_refusal:d.source_refusal,hresult:d.hresult,projection_bits:d.projection_bits,
        })
    }
    fn set_preview_clearer(&mut self, clearer:Option<crate::InputClearer>) {
        self.preview_clearer=clearer.clone();
        self.preview.set_before_clear(clearer.map(|clearer| Arc::new(move||{
            let token=clearer();
            Arc::new(move||match token.status(){
                crate::InputClearanceStatus::Pending=>None,
                crate::InputClearanceStatus::Cleared=>Some(true),
                crate::InputClearanceStatus::Failed=>Some(false),
            }) as writepilot_replace::preview::ClearPoll
        }) as writepilot_replace::preview::BeforeClear));
    }
    fn reservation_supported(&self, reading:&crate::Reading)->bool {
        self.preview_enabled && writepilot_replace::preview::reservation_supported(reading)
    }
    fn needs_reservation_clearance(&self,reading:&crate::Reading,additional_lines:u8)->bool {
        if additional_lines==0 || !self.reservation_supported(reading) || self.preview.blocks_presentation(reading) {return false;}
        let before=writepilot_replace::preview::canonical(&reading.field.before);
        if self.reservation_failed.as_ref().is_some_and(|(t,b)|*t==reading.target && *b==before) {return false;}
        !self.reservation_frame.as_ref().is_some_and(|old|old.target==reading.target && old.before==before
            && match old.status.load(Ordering::Acquire) {0|3=>true,1=>old.lines>=additional_lines,_=>true})
    }
    fn reserve_preview(&mut self, reading:&crate::Reading, additional_lines:u8, clearance:Option<crate::InputClearance>)->crate::PreviewPreparation {
        use crate::PreviewPreparation as State;
        if self.preview.blocks_presentation(reading) {return State::Pending;}
        let before=writepilot_replace::preview::canonical(&reading.field.before);
        if let Some(old)=self.reservation_frame.as_ref() {
            if old.target==reading.target && old.before==before {
                match old.status.load(Ordering::Acquire) {
                    0|3=>return State::Pending,
                    1 if old.lines>=additional_lines=>return State::Ready{additional_lines:old.lines},
                    2=>return State::Unavailable,
                    _=>{},
                }
            }
        }
        if self.reservation_failed.as_ref().is_some_and(|(t,b)|*t==reading.target && *b==before) {return State::Unavailable;}
        if additional_lines==0 {return State::Ready{additional_lines:0};}
        if !self.reservation_supported(reading) {return State::Unavailable;}
        if let Some(old)=self.reservation_frame.take() {old.live.store(false,Ordering::Release);}
        let live=Arc::new(AtomicBool::new(true));
        let status=Arc::new(AtomicU8::new(3));
        let completed=Arc::new(AtomicBool::new(false));
        self.reservation_frame=Some(ReservationFrame {target:reading.target.clone(),before:before.clone(),lines:additional_lines,
            live,status:status.clone(),completed,ready_read:None,pending_start:Some((reading.clone(),clearance))});
        self.reservation_failed=None;
        self.queue_reservation_when_cleared();
        if status.load(Ordering::Acquire)==2 {State::Unavailable}else{State::Pending}
    }
    fn poll_preview(&mut self)->bool {
        if self.awaiting_capture{return self.reacquire_capture();}
        self.queue_reservation_when_cleared();
        let busy=writepilot_hook::InputBarrier::clearing(&self.preview)
            || self.reservation_frame.as_ref().is_some_and(|frame|matches!(frame.status.load(Ordering::Acquire),0|3));
        let became_idle=self.preview_was_busy && !busy;
        self.preview_was_busy=busy;
        let retained=self.preview.take_retained_change();
        let Some(frame)=self.reservation_frame.as_ref() else{return became_idle || retained;};
        let complete=frame.completed.swap(false,Ordering::AcqRel);
        if complete && frame.status.load(Ordering::Acquire)==2 {
            self.reservation_failed=Some((frame.target.clone(),frame.before.clone()));
        }
        complete || became_idle || retained
    }
    fn show_preview(&mut self, reading: &crate::Reading, text: &str) -> Option<crate::Presentation> {
        if !self.preview_enabled || !writepilot_replace::preview::supported(reading) { return None; }
        if let Some((target, before, old_text, receipt)) = &self.preview_frame {
            if *target == reading.target && *before == reading.field.before && old_text == text
                && matches!(receipt.status(), crate::PresentationStatus::Pending | crate::PresentationStatus::Visible) {
                return Some(receipt.clone());
            }
        }
        self.preview_generation += 1;
        let receipt = crate::Presentation::pending(self.preview_generation | (1u64 << 63), crate::PresentationKind::Hint);
        let staged = receipt.clone();
        let ack = receipt.clone();
        if !self.preview.show(reading, text, Arc::new(move || staged.staged()), Arc::new(move |visible| ack.complete(visible))) { return None; }
        self.preview_frame = Some((reading.target.clone(), reading.field.before.clone(), text.into(), receipt.clone()));
        Some(receipt)
    }
    fn hide_preview(&mut self,reason:crate::HideReason) {
        if self.preview.kind()==Some(writepilot_replace::preview::PreviewKind::Reservation)
            && !writepilot_hook::InputBarrier::clearing(&self.preview)
            && matches!(reason,crate::HideReason::TextChanged|crate::HideReason::UsedUp|crate::HideReason::NothingLeft
                |crate::HideReason::Copy|crate::HideReason::Rejected|crate::HideReason::Diverged|crate::HideReason::Accepted) {
            return;
        }
        self.clear_preview();
    }
    fn clear_preview(&mut self) {
        if let Some((_, _, _, receipt)) = self.preview_frame.take() { receipt.revoke(); }
        if let Some(frame)=self.reservation_frame.take() {
            self.preview_was_busy=true;
            frame.live.store(false,Ordering::Release);
            self.reservation_failed=Some((frame.target,frame.before));
        }
        writepilot_hook::InputBarrier::request_clear(&self.preview);
    }
    fn stop_preview(&mut self) { self.clear_preview(); let _ = self.preview.stop(); }
    fn clear_preview_for_context(&mut self) -> bool { self.clear_preview(); self.preview.clear_wait() }
    fn project_preview(&mut self, reading: &mut crate::Reading) -> bool {
        // Do not admit an old queued raw tail after retirement's counter reached
        // zero: only a reading begun after this hook acquisition is eligible.
        if self.awaiting_capture || writepilot_replace::preview::retirement_pending() || reading.at_ms<=self.admission_after_ms{return false;}
        if self.preview.retained_busy(){return false;}
        if self.preview.blocks_presentation(reading)
            && self.preview.kind()==Some(writepilot_replace::preview::PreviewKind::Reservation) {return false;}
        if let Some(frame)=self.reservation_frame.as_ref().filter(|f|f.target==reading.target) {
            if matches!(frame.status.load(Ordering::Acquire),0|3) {return false;}
            if frame.status.load(Ordering::Acquire)==1 && self.preview.kind()==Some(writepilot_replace::preview::PreviewKind::Reservation) {
                let raw_before=writepilot_replace::preview::canonical(&reading.field.before);
                let Some(geometry)=self.preview.reservation_geometry(&reading.target,&raw_before) else{return false;};
                let raw_after=writepilot_replace::preview::canonical(&reading.field.after);
                if raw_after!="\n\u{a0}".repeat(frame.lines as usize) {return false;}
                if reading.geometry.element!=Some(geometry.field) {return false;}
                let Some(expected)=geometry.prefix_lines.last() else{return false;};
                let Some(current)=reading.geometry.line_before.as_ref().map(|(r,_)|r).or(reading.geometry.line.as_ref()) else{return false;};
                if current.top!=expected.top || current.bottom!=expected.bottom
                    || current.left>expected.left || current.right<expected.right {return false;}
                // Reads begun while native input moved the caret to the blank
                // tail are withheld; the post-ready request will read the restored caret.
                let mut projected=reading.clone();
                if !self.preview.project(&mut projected) {return false;}
                *reading=projected;
                if let Some(step)=geometry.native_line_step {reading.geometry.line_step=Some(step);}
                if let Some(frame)=self.reservation_frame.as_mut() {frame.before=raw_before;frame.ready_read=Some(reading.seq);}
                return true;
            }
            if frame.ready_read.is_some_and(|seq|reading.seq<seq) {return false;}
        }
        let safe = self.preview.project(reading);
        if !safe { self.clear_preview(); }
        if safe && let Some(geometry)=self.preview.reservation_geometry(&reading.target,&reading.field.before)
            && let Some(step)=geometry.native_line_step {reading.geometry.line_step=Some(step);}
        safe
    }
    fn start_accept(&mut self, request: crate::acceptance::AcceptRequest) { self.acceptance.submit(request); }
    fn poll_accept(&mut self) -> Vec<crate::acceptance::AcceptResult> {
        self.acceptance.poll()
    }
    fn continue_accept(&mut self, target: writepilot_hook::Target, lease: writepilot_hook::AcceptLease,
        candidate: KeySnapshot, cancel: writepilot_hook::AcceptCancellation) -> bool {
        self.hook.continue_accept(target, lease, candidate, cancel)
    }
    fn start_continuation(&mut self, lease: writepilot_hook::AcceptLease) { self.hook.start_continuation(lease); }
    fn finish_accept(&mut self, lease: writepilot_hook::AcceptLease, replay: bool) { self.hook.finish_accept(lease, replay); }
    fn finish_rewrite_shortcut(&mut self, target: &Target, lease: writepilot_hook::AcceptLease, replay: bool) {
        self.hook.finish_rewrite_shortcut(&hook_target(target), lease, replay);
    }
    fn accept_lease_valid(&self, lease: writepilot_hook::AcceptLease) -> bool { self.hook.accept_lease_valid(lease) }
    fn claim_rewrite_shortcut(&mut self, target: &Target, lease: writepilot_hook::AcceptLease) -> bool {
        let source = writepilot_hook::Target { foreground: target.foreground, focus: target.focus,
            pid: target.pid, element_id: target.element_id.clone() };
        self.hook.claim_shortcut(&source, lease).is_ok()
    }

    fn publish(&mut self, snapshot: KeySnapshot) {
        self.hook.publish(snapshot);
    }
    fn set_rewrite_source(&mut self, source: Option<RewriteSource>) {
        self.hook.set_rewrite_source(source);
    }
    fn publish_presented(&mut self, snapshot: KeySnapshot, checks: writepilot_hook::PresentationChecks) {
        self.hook.publish_presented(snapshot, checks);
    }

    fn insert_text(&mut self, text: &str, target: &Target) -> Result<(), InputError> {
        if !self.preview.clear_wait() { return Err(InputError::TargetCheckUnavailable("native draft cleanup is not confirmed".into())); }
        self.hook.insert_text(text, &hook_target(target))
    }

    fn paste_text(&mut self, text: &str, target: &Target) -> Result<(), Refusal> {
        if !self.preview.clear_wait() { return Err(Refusal::FieldUnavailable("native draft cleanup is not confirmed".into())); }
        writepilot_replace::paste_text(text, target, &self.hook)
    }

    fn send_chord(&mut self, chord: Chord, target: &Target) -> Result<(), InputError> {
        if !self.preview.clear_wait() { return Err(InputError::TargetCheckUnavailable("native draft cleanup is not confirmed".into())); }
        self.hook.send_chord(chord, &hook_target(target))
    }

    fn hold_keys(&mut self, ms: u64) {
        if self.held.is_none() {
            self.held = Some(self.hook.delay_user_keyboard_for(std::time::Duration::from_millis(ms)));
        }
    }

    fn release_keys(&mut self) {
        if let Some(mut held) = self.held.take() {
            // an expired hold has already let the keys go; its error tells nothing more to do
            let _ = held.finish();
        }
    }

    fn release_accept_hold(&mut self) {
        let _ = self.hook.release_accept_hold();
    }

    fn rewrite_capture(&mut self, target: &Target) -> Result<Capture, Refusal> {
        if !self.preview.clear_wait() { return Err(Refusal::FieldUnavailable("native draft cleanup is not confirmed".into())); }
        let target = target.clone();
        let deadline = Instant::now() + CAPTURE_DEADLINE;
        self.rewrite
            .run_with_abandoned_result(CAPTURE_DEADLINE, move || writepilot_replace::capture(&target, deadline), |result| {
                if let Ok(capture) = result { let _ = writepilot_replace::restore_caret(&capture, None); }
            })
            .unwrap_or_else(|late| Err(Refusal::FieldUnavailable(late_reason(late))))
    }

    fn rewrite_restore_caret(&mut self, capture: &Capture) {
        let capture = capture.clone();
        let deadline = Instant::now() + CAPTURE_DEADLINE;
        let _ = self.rewrite.run(CAPTURE_DEADLINE, move || writepilot_replace::restore_caret(&capture, Some(deadline)));
    }

    fn rewrite_replace(&mut self, capture: &Capture, text: &str) -> ReplaceOutcome {
        if !self.preview.clear_wait() { return ReplaceOutcome::Refused(Refusal::FieldUnavailable("native draft cleanup is not confirmed".into())); }
        let (capture, text, hook) = (capture.clone(), text.to_string(), self.hook.clone());
        let abandoned_capture = capture.clone();
        match self.rewrite.run_with_abandoned_result(REPLACE_DEADLINE, move || {
            writepilot_replace::replace(&capture, &text, &hook)
        }, move |outcome| {
            if !matches!(outcome, ReplaceOutcome::Replaced(_) | ReplaceOutcome::NotConfirmed(Confirmation::Replaced)) {
                let _ = writepilot_replace::restore_caret(&abandoned_capture, None);
            }
        }) {
            Ok(outcome) => outcome,
            // nothing was typed yet
            Err(Late::Busy) => ReplaceOutcome::Refused(Refusal::FieldUnavailable(late_reason(Late::Busy))),
            // the replacement may still go on: the window says it was not confirmed
            Err(Late::TimedOut) => ReplaceOutcome::NotConfirmed(Confirmation::NotReplaced {
                reason: format!("{}; check the text in the field", late_reason(Late::TimedOut)),
                variant_left_in_clipboard: false,
            }),
        }
    }

    fn set_compatibility(&mut self, apps: Vec<String>) {
        self.compatibility=apps.clone();
        self.hook.set_compatibility(apps);
    }

    fn set_quiet(&mut self, quiet: bool) {
        self.quiet=quiet;
        self.hook.set_quiet(quiet);
    }
}

impl WinHook {
    /// The same native input/acceptance backend used by the application. Field and
    /// engine sources remain injectable through `spawn` for deterministic stands.
    pub fn from_hook(hook: Arc<Hook>) -> Self {
        let accept_hook = hook.clone();
        let preview = writepilot_replace::preview::Controller::start();
        let preview_barrier_registered=hook.set_input_barrier(Arc::new(preview.clone()));
        let preview_enabled = preview_barrier_registered && preview.bind_hook(&hook);
        writepilot_replace::preview::observe_hook_ready(preview_enabled);
        let accept_preview = preview.clone();
        let acceptance = crate::acceptance::AcceptanceWorker::start_with_clipboard(
            move |request| {
                if let Some(outcome) = accept_preview.accept(&request.target, &request.before, &request.text,
                    accept_hook.clone(), request.lease, request.cancellation.clone()) { outcome }
                else { writepilot_replace::accept_text(&request.text, &request.before, &request.after,
                    &request.target, &accept_hook, request.lease, &request.cancellation) }
            },
            writepilot_replace::acceptance_clipboard_deadline,
            writepilot_replace::restore_due_acceptance_clipboard,
            writepilot_replace::finish_acceptance_clipboard,
        );
        let awaiting_capture=!hook.owns_capture();
        Self { hook, acceptance, rewrite: Deadline::new(), held: None, preview, preview_enabled,preview_barrier_registered,
            preview_generation: 0, preview_frame: None, reservation_frame:None, reservation_failed:None, preview_was_busy:false,
            restart_feed:None,awaiting_capture,last_capture_retry:None,admission_after_ms:writepilot_hook::now_ms(),preview_clearer:None,compatibility:Vec::new(),quiet:false }
    }
}

/// What the context thread does.
enum Job {
    Screen {
        ticket: u64,
        window: isize,
        field: Rect,
        language: Option<String>,
    },
    Clipboard(FieldKey),
}

/// The screen and the clipboard in their own thread: recognition takes tens of milliseconds and the clipboard may be
/// held by another program, neither may hold up the loop.
pub struct WinContext(Sender<Job>);

impl WinContext {
    fn start(feed: Feed, events: Sender<RuntimeEvent>) -> WinContext {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("writepilot-runtime-context".into())
            .spawn(move || context_thread(rx, feed, events))
            .expect("context thread");
        WinContext(tx)
    }
}

fn context_thread(rx: Receiver<Job>, feed: Feed, events: Sender<RuntimeEvent>) {
    let aware = set_thread_per_monitor_v2();
    let mut recognizer = None;
    while let Ok(first) = rx.recv() {
        // only the newest capture still belongs to a field: older ones waiting behind it are answered empty
        let mut jobs = vec![first];
        jobs.extend(rx.try_iter());
        let newest = jobs.iter().rposition(|j| matches!(j, Job::Screen { .. }));
        for (i, job) in jobs.into_iter().enumerate() {
            let sent = match job {
                Job::Screen { ticket, .. } if Some(i) != newest => feed.send(Input::Screen {
                    ticket,
                    text: String::new(),
                }),
                Job::Screen {
                    ticket,
                    window,
                    field,
                    language,
                } => {
                    let text = if !aware {
                        Err("the context thread is not Per-Monitor-V2 DPI aware".to_string())
                    } else {
                        if recognizer.is_none() {
                            recognizer = Recognizer::new().ok();
                        }
                        match recognizer.as_mut() {
                            Some(r) => {
                                let preferred: Vec<String> =
                                    language.into_iter().chain(keyboard_languages()).collect();
                                r.screen_context(window, field, &preferred)
                                    .map_err(|e| e.to_string())
                            }
                            None => Err("Windows text recognition is not available".to_string()),
                        }
                    };
                    let text = text.unwrap_or_else(|reason| {
                        let _ = events.send(RuntimeEvent::ScreenUnavailable { reason });
                        String::new()
                    });
                    feed.send(Input::Screen { ticket, text })
                }
                Job::Clipboard(field) => match read_clipboard() {
                    Some((text, flags)) => feed.send(Input::Clipboard { field, text, flags }),
                    None => true,
                },
            };
            if !sent {
                return;
            }
        }
    }
}

impl ContextSource for WinContext {
    fn capture_screen(
        &mut self,
        ticket: u64,
        target: &Target,
        field: Rect,
        language: Option<&str>,
    ) {
        let _ = self.0.send(Job::Screen {
            ticket,
            window: target.foreground,
            field,
            language: language.map(str::to_string),
        });
    }

    fn read_clipboard(&mut self, field: FieldKey) {
        let _ = self.0.send(Job::Clipboard(field));
    }
}

/// `GetSystemPowerStatus` (`writepilot_engine::hardware::power`).
pub struct WinPower;

impl PowerSource for WinPower {
    fn power(&mut self) -> Power {
        writepilot_engine::hardware::power()
    }
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

pub struct WinField(FieldReader);
impl WinField { pub fn new(reader: FieldReader) -> Self { Self(reader) } }

impl FieldSource for WinField {
    fn read_now(&mut self) {
        self.0.read_now();
    }

    fn read_after_key(&mut self) {
        self.0.read_after_key();
    }

    fn set_compatibility(&mut self, apps: Vec<String>) {
        self.0.set_compatibility(apps);
    }

    fn set_quiet(&mut self, quiet: bool) {
        self.0.set_quiet(quiet);
    }
}

/// `SHQueryUserNotificationState`: only exclusive full-screen Direct3D counts. A borderless window over
/// the whole screen or a browser in F11 (`QUNS_BUSY`) may hold a field one writes in, so it is left to the ordinary
/// «no field» rule; a failed call is not full screen.
pub struct WinFullscreen;

impl crate::FullscreenSource for WinFullscreen {
    fn exclusive_fullscreen(&mut self) -> bool {
        use windows::Win32::UI::Shell::{QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
        // SAFETY: no arguments; the state comes back by value.
        unsafe { SHQueryUserNotificationState() }.is_ok_and(|state| state == QUNS_RUNNING_D3D_FULL_SCREEN)
    }
}

/// The engine client, or none while no model is installed: then requests get numbers and no replies, except Rewrite,
/// which fails at once (its window would otherwise wait for ever).
pub struct WinEngine {
    client: Option<Client>,
    next_id: u64,
    /// Replies made here without a client.
    pending: Vec<Event>,
}

impl Engine for WinEngine {
    fn suggest(&mut self, stable: &str, typed: &str, max_words: u32) -> u64 {
        match &self.client {
            Some(c) => c.suggest(stable, typed, max_words),
            None => {
                self.next_id += 1;
                self.next_id
            }
        }
    }

    fn alts(&mut self, stable: &str, typed: &str, count: u32) -> u64 {
        match &self.client {
            Some(c) => c.alternatives(stable, typed, count),
            None => {
                self.next_id += 1;
                self.next_id
            }
        }
    }

    fn score(&mut self, stable: &str, typed: &str, words: &[String]) -> u64 {
        match &self.client {
            Some(c) => c.score(stable, typed, words),
            None => {
                self.next_id += 1;
                self.next_id
            }
        }
    }

    fn rewrite(&mut self, instruction: &str, text: &str, max_tokens: u32) -> u64 {
        match &self.client {
            Some(c) => c.rewrite(instruction, text, max_tokens),
            None => {
                self.next_id += 1;
                self.pending.push(no_engine_reply(self.next_id));
                self.next_id
            }
        }
    }

    fn cancel(&mut self, id: u64) {
        if let Some(c) = &self.client {
            c.cancel(id);
        }
    }

    fn poll(&mut self) -> Vec<Event> {
        let mut events = std::mem::take(&mut self.pending);
        if let Some(c) = &self.client {
            events.extend(c.events().try_iter());
        }
        events
    }
}

fn relay_hook_events(feed:Feed,events:Receiver<crate::HookEvent>) {
    std::thread::Builder::new().name("writepilot-runtime-hook-feed".into()).spawn(move||{
        for event in events {if !feed.send(Input::Hook(event)){break;}}
    }).expect("hook feed thread");
}

/// The reply to a Rewrite request when no engine runs.
fn no_engine_reply(id: u64) -> Event {
    Event::Finished {
        id,
        outcome: Outcome::Error("the model is not loaded".into()),
    }
}

/// Starts the loop with the keyboard hook, the field reader and the engine (`None`: no model yet; a new model means a
/// new [`Runtime`]). `data_dir` is the application's data directory: the personalization store with its key under
/// DPAPI lives there (`None`: nothing is recorded or counted). `make_view` builds the suggestion window in the loop's
/// thread.
pub fn start<V, MV>(
    settings: Settings,
    engine: Option<ClientConfig>,
    data_dir: Option<PathBuf>,
    make_view: MV,
    events: Sender<RuntimeEvent>,
) -> Runtime
where
    V: SuggestionView + 'static,
    MV: FnOnce() -> V + Send + 'static,
{
    let status = events.clone();
    let context_events = events.clone();
    spawn(
        settings,
        events,
        move |feed| {
            let (hook, hook_events) = Hook::start();
            relay_hook_events(feed.clone(),hook_events);
            let restart_feed=feed.clone();
            // The reader stamps readings with its own clock, which starts in its thread after this point: adding this
            // reading of the shared clock gives a time no later than the true one, so a reading is never taken for
            // newer than a key it may predate.
            let epoch = writepilot_hook::now_ms();
            let (reader, readings) = FieldReader::start_with_events();
            let context = WinContext::start(feed.clone(), context_events);
            let cloud_feed = feed.clone();
            std::thread::Builder::new()
                .name("writepilot-runtime-field-feed".into())
                .spawn(move || {
                    for event in readings {
                        let input = match event {
                            FieldEvent::Reading(mut r) => {
                                r.at_ms += epoch;
                                Input::Reading(Box::new(r))
                            }
                            FieldEvent::FocusChanged { seq } => Input::FocusChanged { seq },
                            FieldEvent::WindowMoving => Input::WindowMoving,
                            FieldEvent::WindowMoveEnded => Input::WindowMoveEnded,
                        };
                        if !feed.send(input) {
                            break;
                        }
                    }
                })
                .expect("field feed thread");
            let client = match engine.map(Client::start) {
                Some(Ok(c)) => Some(c),
                Some(Err(reason)) => {
                    let _ = status.send(RuntimeEvent::Engine(EngineStatus::Unavailable(reason)));
                    None
                }
                None => {
                    let _ = status.send(RuntimeEvent::Engine(EngineStatus::Unavailable(
                        "no model installed".into(),
                    )));
                    None
                }
            };
            // a store that did not open says why and is opened again by «Delete All…»
            let store: Option<Box<dyn DataStore>> = data_dir.map(|dir| {
                Box::new(SqlStore::open_or_retry(move || SqlStore::open_protected(&dir)))
                    as Box<dyn DataStore>
            });
            let services = Services {
                context: Box::new(context),
                power: Box::new(WinPower),
                fullscreen: Box::new(WinFullscreen),
                cloud: Box::new(CloudThreads::new(cloud_feed)),
                store,
                unix_ms: Box::new(unix_ms),
            };
            let hook = Arc::new(hook);
            let mut backend=WinHook::from_hook(hook);backend.restart_feed=Some(restart_feed);
            (
                backend,
                WinField(reader),
                WinEngine {
                    client,
                    next_id: 0,
                    pending: Vec::new(),
                },
                make_view(),
                services,
            )
        },
        writepilot_hook::now_ms,
    )
}
