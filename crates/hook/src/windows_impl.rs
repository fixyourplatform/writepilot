use crate::{
    HookEvent, HookNotice, HookState, HookProbeDiagnostics, InputError, Target, AcceptLease, AcceptCancellation, AcceptInput, AcceptOutcome, MutationRisk,
    logic::{
        AwaitHintReplay, BufferedKey, HookInputClass, KeyboardDelayState, ModifierState, Watchdog, WatchdogInterval,
        MouseHookAction, capture_repairs, classify_hook_input, decide_quiet_key, draft_capture_available,
        mouse_capture_ok, mouse_hook_action, mouse_hook_install_state, numpad_key, watchdog_interval,
        initial_cleanup_transitions, reconcile_cleanup_transitions,
        utf16_key_events, begin_accept_hold_for_decision, ReplayResult, ReplayStamp, ReplayTarget, ReplayFocus, replay_focus, modifier_scan, released_modifier, BarrierReplayState,
        replay_target_matches,
    },
    logic::{ElementWindowRelation, TargetIdentity},
};
use std::{
    cell::RefCell,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{ERROR_INVALID_HOOK_HANDLE, GetLastError, HWND, LPARAM, LRESULT, SetLastError, WIN32_ERROR, WPARAM},
    System::{
        Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        Ole::{SafeArrayDestroy, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound},
        Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
    },
    UI::{
        Accessibility::{CUIAutomation8, HWINEVENTHOOK, IUIAutomation, SetWinEventHook, UnhookWinEvent},
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
            KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
        },
        WindowsAndMessaging::{
            CallNextHookEx, DispatchMessageW, EVENT_OBJECT_FOCUS, EVENT_SYSTEM_FOREGROUND, GA_ROOT, GUITHREADINFO, GetAncestor,
            GetClassNameW, GetForegroundWindow, GetGUIThreadInfo, GetMessageW,
            GetWindowThreadProcessId, HHOOK, IsChild,
            KBDLLHOOKSTRUCT, KillTimer, LLKHF_EXTENDED, LLKHF_UP, MSG, PM_NOREMOVE, PeekMessageW,
            PostThreadMessageW, SetTimer, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx,
            WH_KEYBOARD_LL, WH_MOUSE_LL, WM_QUIT, WM_TIMER,
        },
    },
};
use writepilot_core::keys::{Chord, Decision, KeyEvent, KeyGate, KeySnapshot, Mods, RewriteSource, Scan};

const INPUT_TAG: usize = crate::OWN_INPUT_TAG;
const WATCHDOG_TAG: usize = 0x5750_5744_5445_5354;
const KEYBOARD_REPLAY_TAG: usize = 0x5750_4B42_4452_5031;
const WM_REINSTALL_HOOK: u32 = 0x8000 + 0x41;
const WM_REPLAY_DELAYED_KEYS: u32 = 0x8000 + 0x42;
const WM_START_DELAY_TIMER: u32 = 0x8000 + 0x43;
const WM_ACCEPT_COMMAND: u32 = 0x8000 + 0x44;
const WM_INPUT_BARRIER_READY: u32 = 0x8000 + 0x45;
const WM_INPUT_BARRIER_FAILED: u32 = 0x8000 + 0x46;
const WM_RECONCILE_MOUSE: u32 = 0x8000 + 0x47;
const WM_RECONCILE_INPUT_BARRIER: u32 = 0x8000 + 0x48;
const TARGET_CHECK_TIMEOUT: Duration = Duration::from_millis(250);
const PROBE_INTERVAL: Duration = Duration::from_millis(750);
const PROBE_VK: u16 = 0x87; // VK_F24, swallowed by this hook when tagged as a probe.

static PROBE_COUNT: AtomicU64 = AtomicU64::new(0);
static CALLBACK_COUNT: AtomicU64 = AtomicU64::new(0);
static LAST_FAILED_PROBE: Mutex<Option<HookProbeDiagnostics>> = Mutex::new(None);
static HOOK_THREAD_ID: AtomicU32 = AtomicU32::new(0);
static HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);
static MOUSE_HOOK_INSTALLED: AtomicBool = AtomicBool::new(false);
static QUIET_REQUESTED: AtomicBool = AtomicBool::new(false);
static SHUTDOWN: AtomicBool = AtomicBool::new(false);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static TARGET_READER: OnceLock<Result<mpsc::Sender<TargetRequest>, String>> = OnceLock::new();
static REWRITE_FOCUS_EPOCH: AtomicU64 = AtomicU64::new(0);
// Six fixed branch counters plus one fixed accept-all observation. No ring,
// arbitrary keys, text or waits in the low-level callback; observation never gates input.
static PREVIEW_BRANCHES: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
static PREVIEW_ALL_STATE: Mutex<[u64; 9]> = Mutex::new([0; 9]);
static PREVIEW_STATE_DROPPED: AtomicU64 = AtomicU64::new(0);

pub fn native_preview_gate_diagnostics() -> crate::NativePreviewGateDiagnostics {
    crate::NativePreviewGateDiagnostics {
        quiet_preserved: PREVIEW_BRANCHES[0].load(Ordering::Relaxed), command_clears: PREVIEW_BRANCHES[1].load(Ordering::Relaxed),
        passed_clears: PREVIEW_BRANCHES[2].load(Ordering::Relaxed), all_held: PREVIEW_BRANCHES[3].load(Ordering::Relaxed),
        all_gate_pass: PREVIEW_BRANCHES[4].load(Ordering::Relaxed), all_gate_accept: PREVIEW_BRANCHES[5].load(Ordering::Relaxed),
        snapshot_dropped: PREVIEW_STATE_DROPPED.load(Ordering::Relaxed),
        all_state: *PREVIEW_ALL_STATE.lock().unwrap_or_else(|e| e.into_inner()),
    }
}

struct PublishedSnapshot {
    number: u64,
    snapshot: KeySnapshot,
    presentations: Option<crate::PresentationChecks>,
}
struct BarrierPacket {
    input: INPUT,
    at_ms: u64,
    hit: Option<(isize, windows::Win32::Foundation::POINT)>,
    reservation_owned: bool,
    returned_acceptance: bool,
    returned_await_hint: Option<(AcceptLease, Scan)>,
    modifier_scan:Option<Scan>,
    retained:Option<bool>,
    recovery:Option<u64>,
}

struct RewriteHold {
    source: Target,
    invalidated: bool,
}

struct VerifiedRewriteTarget {
    target: Target,
    epoch: u64,
}

struct HookContext {
    snapshots: mpsc::Receiver<PublishedSnapshot>,
    rewrite_sources: mpsc::Receiver<Option<RewriteSource>>,
    events: mpsc::Sender<HookEvent>,
    gate: KeyGate,
    presentations: Option<crate::PresentationChecks>,
    modifiers: ModifierState,
    physical_modifiers: ModifierState,
    snapshot_number: u64,
    accept_target: Option<ReplayTarget>,
    accept_replay_origin: Option<ReplayStamp>,
    accept_command: Option<(AcceptLease, Chord, bool)>,
    // The replay queue can outlive the command that held it.
    await_hint_replay: Option<(AcceptLease, AwaitHintReplay)>,
    transferred_press: Option<BufferedKey>,
    shortcut_claim: Option<AcceptCancellation>,
    rewrite_hold: Option<RewriteHold>,
    rewrite_key: Option<(Scan, u64)>,
    rewrite_focus_hook_available: bool,
    accept_at_ms: u64,
    native_accept: bool,
    keyboard_delay: Arc<KeyboardDelayState>,
    input_barrier: Arc<OnceLock<RegisteredInputBarrier>>,
    barrier_input: Vec<BarrierPacket>,
    barrier_target: Option<ReplayTarget>,
    barrier_replay:BarrierReplayState,
    recovery_sequence:u64,
    recovery_down:Option<(u64,isize,windows::Win32::Foundation::POINT)>,
    popup_intent:crate::logic::PopupIntent,
}

struct RegisteredInputBarrier {
    barrier: Arc<dyn crate::InputBarrier>,
    initial_seen: u64,
}

impl HookContext {
    fn input_barrier(&self) -> Option<&Arc<dyn crate::InputBarrier>> {
        self.input_barrier.get().map(|registration| &registration.barrier)
    }

    fn mark_await_hint_returned(&mut self, lease: AcceptLease, scan: Scan) {
        if lease.generation == self.keyboard_delay.generation()
            && let Some((_, replay)) = self.await_hint_replay.as_mut().filter(|(owned, _)| *owned == lease)
        {
            replay.returned(&mut self.gate, scan);
        }
    }

    fn capture_in_flight(&self) -> bool {
        // The keyboard delay stays active through AwaitHint and its replay,
        // including when another acceptance takes over the unsent keys.
        !self.barrier_input.is_empty() || self.rewrite_hold.is_some()
            || self.keyboard_delay.active.load(Ordering::Acquire)
    }

    fn quiet_keyboard(&self) -> bool {
        QUIET_REQUESTED.load(Ordering::Acquire) && !self.capture_in_flight()
            && self.input_barrier().is_none_or(|barrier| !barrier.active())
    }

    fn report_pending_rewrite_pass(&mut self) {
        if let Some(reason) = self.gate.take_rewrite_pass() {
            let _ = self.events.send(HookEvent::RewriteKeyPassed(reason));
        }
    }
}

fn is_accept_all_down(c: &HookContext, event: KeyEvent) -> bool {
    event.down && c.gate.snapshot().bindings.accept_all.is_some_and(|b| b.scan == event.scan)
}
fn observe_all(c: &HookContext, event: KeyEvent, visible: bool, replayed: bool) {
    if !is_accept_all_down(c, event) { return; }
    let snap = c.gate.snapshot();
    let offer = snap.offered.as_ref();
    let barrier = c.input_barrier();
    let flags = u64::from(offer.is_some()) | (u64::from(visible) << 1)
        | (u64::from(c.keyboard_delay.active.load(Ordering::Acquire)) << 2)
        | (u64::from(barrier.is_some_and(|b| b.active())) << 3)
        | (u64::from(barrier.is_some_and(|b| b.clearing())) << 4)
        | (u64::from(!c.barrier_input.is_empty()) << 5)
        | (u64::from(event.mods.ctrl) << 6) | (u64::from(event.mods.alt) << 7)
        | (u64::from(event.mods.shift) << 8) | (u64::from(event.mods.win) << 9)
        | (u64::from(replayed) << 10) | (u64::from(c.gate.input_is_stale()) << 11);
    let receipt = c.presentations.as_ref().and_then(|p| p.offered.as_ref()).map_or(0, |r| r.generation);
    if let Ok(mut state) = PREVIEW_ALL_STATE.try_lock() {
        *state = [crate::now_ms(), c.snapshot_number, receipt, snap.valid_until,
            offer.map_or(0, |o| o.lineage), c.gate.consumed_offset() as u64,
            offer.map_or(0, |o| o.end as u64), offer.map_or(0, |o| o.start as u64), flags];
    } else { PREVIEW_STATE_DROPPED.fetch_add(1, Ordering::Relaxed); }
}
fn observe_all_decision(c: &HookContext, event: KeyEvent, decision: &Decision) {
    if !is_accept_all_down(c, event) { return; }
    if matches!(decision, Decision::Pass) { PREVIEW_BRANCHES[4].fetch_add(1, Ordering::Relaxed); }
    if matches!(decision, Decision::Swallow(Some(writepilot_core::keys::Command::AcceptAll { .. }))) {
        PREVIEW_BRANCHES[5].fetch_add(1, Ordering::Relaxed);
    }
}

thread_local! {
    static CONTEXT: RefCell<Option<HookContext>> = const { RefCell::new(None) };
}

pub struct Hook {
    snapshots: mpsc::Sender<PublishedSnapshot>,
    rewrite_sources: mpsc::Sender<Option<RewriteSource>>,
    accept_commands: mpsc::Sender<AcceptJob>,
    publish_lock: Mutex<()>,
    next_snapshot: AtomicU64,
    thread_id: u32,
    watchdog: Option<JoinHandle<()>>,
    hook_thread: Option<JoinHandle<()>>,
    owns_instance: bool,
    keyboard_delay: Arc<KeyboardDelayState>,
    compatibility: Mutex<Vec<String>>,
    input_barrier: Arc<OnceLock<RegisteredInputBarrier>>,
}

/// Ask the hook to check whether held input can now be released.
pub fn wake_input_barrier() {
    let thread = HOOK_THREAD_ID.load(Ordering::Acquire);
    if thread != 0 { let _ = unsafe { PostThreadMessageW(thread, WM_INPUT_BARRIER_READY, WPARAM(0), LPARAM(0)) }; }
}
pub fn fail_input_barrier() {
    let thread = HOOK_THREAD_ID.load(Ordering::Acquire);
    if thread != 0 { let _ = unsafe { PostThreadMessageW(thread, WM_INPUT_BARRIER_FAILED, WPARAM(0), LPARAM(0)) }; }
}

pub struct KeyboardDelayGuard {
    state: Arc<KeyboardDelayState>,
    thread_id: u32,
    finished: bool,
    accept_owner: bool,
    generation: u64,
}

impl KeyboardDelayGuard {
    pub fn finish(&mut self) -> Result<(), InputError> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        if self.state.generation() != self.generation { return Ok(()); }
        if self.state.auto_completion() != 0 {
            return replay_completion(self.state.auto_completion());
        }
        let last_owner = if self.accept_owner {
            self.state.release_accept_owner()
        } else {
            self.state.release_owner()
        };
        if !last_owner {
            return Ok(());
        }
        if let Some(expired) = self.state.abort_reason() {
            return Err(if expired {
                InputError::KeyboardDelayExpired
            } else {
                InputError::KeyboardBufferOverflow
            });
        }
        let request = self.state.request_replay();
        let posted = self.thread_id != 0
            && unsafe {
                PostThreadMessageW(
                    self.thread_id,
                    WM_REPLAY_DELAYED_KEYS,
                    WPARAM(self.state.generation() as usize),
                    LPARAM(request as isize),
                )
            }
            .is_ok();
        if !posted {
            return Err(InputError::KeyboardReplayRejected);
        }

        let started = Instant::now();
        loop {
            let completion = self.state.auto_completion();
            if completion != 0 {
                return replay_completion(completion);
            }
            if self.state.replay_completed(request) {
                return Ok(());
            }
            if started.elapsed() >= Duration::from_secs(2) {
                return Err(InputError::KeyboardReplayRejected);
            }
            thread::sleep(Duration::from_millis(1));
        }
    }
}

fn replay_completion(completion: u64) -> Result<(), InputError> {
    match completion {
        1 => Err(InputError::KeyboardDelayExpired),
        2 => Err(InputError::KeyboardBufferOverflow),
        3 => Err(InputError::KeyboardReplayRejected),
        4 => Ok(()),
        _ => Err(InputError::KeyboardReplayRejected),
    }
}

impl Drop for KeyboardDelayGuard {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

enum AcceptJob {
    NativeNoInput { lease: AcceptLease, cancel: AcceptCancellation, reply: mpsc::Sender<()> },
    ClaimNative { target: Target, lease: AcceptLease, cancel: AcceptCancellation, native: bool,
        rewrite_epoch: Option<u64>, reply: mpsc::Sender<Result<(), InputError>> },
    Commit { target: Target, lease: AcceptLease, cancel: AcceptCancellation, inputs: Vec<INPUT>,
        clipboard_sequence: Option<u32>, reply: mpsc::Sender<AcceptOutcome> },
    Continue { target: Target, lease: AcceptLease, candidate: KeySnapshot, cancel: AcceptCancellation },
    StartContinuation { lease: AcceptLease },
    Finish { lease: AcceptLease, replay: bool },
    FinishRewrite { verified_target: Option<VerifiedRewriteTarget>, lease: AcceptLease, replay: bool },
}

/// Exactly one hook-thread turn owns the mutation and expiry decision. No clipboard
/// lock, UIA request, sleep or readback is allowed in this function.
fn execute_accept_job(job: AcceptJob, state: &KeyboardDelayState, thread_id: u32) {
    match job {
        AcceptJob::NativeNoInput { lease, cancel, reply } => {
            CONTEXT.with(|cell| {
                if let Some(c) = cell.borrow_mut().as_mut() {
                    if let Some((old, _, committed)) = c.accept_command.as_mut().filter(|(old, _, _)| *old == lease) {
                        let _ = old;
                        *committed = false;
                        cancel.no_input_sent();
                    }
                }
            });
            let _ = reply.send(());
        }
        AcceptJob::ClaimNative { target, lease, cancel, native, rewrite_epoch, reply } => {
            let expected = ReplayTarget { foreground: target.foreground, focus: target.focus, pid: target.pid };
            let owns = CONTEXT.with(|c| c.borrow().as_ref().is_some_and(|c| c.accept_target == Some(expected)
                && (native || (rewrite_epoch == Some(REWRITE_FOCUS_EPOCH.load(Ordering::Acquire))
                    && c.rewrite_hold.as_ref().is_some_and(|hold|
                        crate::logic::same_deferred_rewrite_source(&hold.source, Some(&target), hold.invalidated))))
                && c.accept_command.as_ref().is_some_and(|(l, _, committed)| *l == lease && !committed)));
            let result = if !owns || !state.can_commit_accept(lease, cancel.cancelled(), crate::now_ms()) {
                Err(InputError::KeyboardDelayExpired)
            } else if replay_target() != Some(expected) {
                Err(InputError::TargetChanged("native acceptance focus changed"))
            } else if native && !cancel.begin_mutation() {
                Err(InputError::KeyboardDelayExpired)
            } else {
                CONTEXT.with(|c| { if let Some(c) = c.borrow_mut().as_mut() {
                    c.native_accept = native;
                    if native {
                        if let Some((_, _, committed)) = c.accept_command.as_mut() { *committed = true; }
                    } else { c.shortcut_claim = Some(cancel.clone()); }
                }});
                Ok(())
            };
            let _ = reply.send(result);
        }
        AcceptJob::Commit { target, lease, cancel, inputs, clipboard_sequence, reply } => {
            let target_now = replay_target();
            let expected = ReplayTarget { foreground: target.foreground, focus: target.focus, pid: target.pid };
            let owns_command = CONTEXT.with(|cell| cell.borrow().as_ref().is_some_and(|c| {
                c.accept_command.as_ref().is_some_and(|(l, _, sent)| *l == lease && !sent) && c.accept_target == Some(expected)
            }));
            let outcome = if !state.can_commit_accept(lease, cancel.cancelled(), crate::now_ms()) || !owns_command {
                AcceptOutcome::refused(InputError::KeyboardDelayExpired)
            } else if target_now != Some(expected) {
                AcceptOutcome::refused(InputError::TargetChanged("focus changed before acceptance commit"))
            } else if clipboard_sequence.is_some_and(|s| unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() } != s) {
                AcceptOutcome::refused(InputError::ClipboardChanged)
            } else if !cancel.begin_mutation() {
                AcceptOutcome::refused(InputError::KeyboardDelayExpired)
            } else {
                // This is the mutation's linearization point. Expiration can only replay
                // after this hook-thread turn, and can no longer return the accepting Tab.
                CONTEXT.with(|cell| {
                    if let Some(c) = cell.borrow_mut().as_mut() {
                        if let Some((_, _, sent)) = c.accept_command.as_mut() { *sent = true; }
                    }
                });
                let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) } as usize;
                let result = if sent == inputs.len() { Ok(()) } else { Err(InputError::InputPartiallyRejected { sent, expected: inputs.len() }) };
                if sent == 0 {
                    cancel.no_input_sent();
                    CONTEXT.with(|cell| {
                        if let Some(c) = cell.borrow_mut().as_mut() {
                            if let Some((_, _, committed)) = c.accept_command.as_mut() { *committed = false; }
                        }
                    });
                }
                AcceptOutcome::sent(result)
            };
            let _ = reply.send(outcome);
        }
        AcceptJob::Continue { target, lease, candidate, cancel } => {
            CONTEXT.with(|cell| {
                let mut cell = cell.borrow_mut();
                let Some(context) = cell.as_mut() else { return };
                update_gate(context);
                let next = continue_confirmed_accept(context, target, lease, candidate, &cancel);
                let _ = context.events.send(HookEvent::AcceptContinuation { previous: lease, next });
            });
        }
        AcceptJob::StartContinuation { lease } => {
            if !state.can_commit_accept(lease, false, crate::now_ms()) { return; }
            CONTEXT.with(|cell| {
                let mut cell = cell.borrow_mut();
                let Some(context) = cell.as_mut() else { return };
                if context.accept_command.as_ref().is_some_and(|(owned, _, _)| *owned == lease)
                    && let Some(key) = context.transferred_press.take()
                {
                    context.gate.hold_transferred_press(key.scan, context.accept_at_ms);
                }
            });
        }
        AcceptJob::Finish { lease, replay } => {
            if !state.owns_accept(lease) { return; }
            return_accepting_key(Some(lease), replay, None);
            release_accept_on_hook(state, thread_id, lease);
        }
        AcceptJob::FinishRewrite { verified_target, lease, replay } => {
            if !state.owns_accept(lease) || !CONTEXT.with(|cell| cell.borrow().as_ref().is_some_and(|c|
                c.rewrite_hold.is_some() && c.accept_command.as_ref().is_some_and(|(owned, _, _)| *owned == lease)
            )) { return; }
            let verified = verified_target.as_ref().filter(|_| state.can_commit_accept(lease, false, crate::now_ms()));
            return_accepting_key(Some(lease), replay, verified);
            release_accept_on_hook(state, thread_id, lease);
        }
    }
}

fn update_gate(context: &mut HookContext) {
    while let Ok(published) = context.snapshots.try_recv() {
        context.snapshot_number = published.number;
        context.gate.publish(published.snapshot);
        context.presentations = published.presentations;
    }
    while let Ok(source) = context.rewrite_sources.try_recv() {
        context.gate.set_rewrite_source(source);
    }
}

fn continue_confirmed_accept(context: &mut HookContext, target: Target, lease: AcceptLease,
    candidate: KeySnapshot, cancel: &AcceptCancellation) -> Option<(AcceptLease, writepilot_core::keys::Command)> {
    let expected = ReplayTarget { foreground: target.foreground, focus: target.focus, pid: target.pid };
    if cancel.cancelled() || context.accept_target != Some(expected) || replay_target() != Some(expected)
        || context.presentations.as_ref().and_then(|checks| checks.target.as_ref()) != Some(&target)
        || !context.accept_command.as_ref().is_some_and(|(owned, _, _)| *owned == lease)
        || !context.barrier_input.is_empty()
    {
        return None;
    }
    let now = crate::now_ms();
    let mods = context.modifiers.mods();
    let (next, (press, command)) = context.keyboard_delay.transfer_accept_to_head(lease, now, |queue| {
        let (count, press, command) =
            crate::logic::confirmed_accept_head(&mut context.gate, candidate, queue, expected, mods, now)?;
        Some((count, (press, command)))
    })?;
    context.accept_command = Some((next, Chord::new(press.scan, mods), false));
    context.await_hint_replay = None;
    context.transferred_press = Some(press);
    context.shortcut_claim = None;
    context.accept_at_ms = now;
    context.accept_replay_origin = press.replay;
    context.native_accept = false;
    Some((next, command))
}

fn release_accept_on_hook(state: &KeyboardDelayState, thread_id: u32, lease: AcceptLease) {
    if state.release_accept_lease(lease) {
        let _ = unsafe { PostThreadMessageW(thread_id, WM_REPLAY_DELAYED_KEYS, WPARAM(lease.generation as usize), LPARAM(0)) };
    }
}

fn chord_inputs(chord: Chord) -> Vec<INPUT> {
    let mut modifiers = Vec::new();
    push_modifiers(&mut modifiers, chord.mods);
    modifiers.iter().map(|scan| scan_input(*scan, false))
        .chain([scan_input(chord.scan, false), scan_input(chord.scan, true)])
        .chain(modifiers.iter().rev().map(|scan| scan_input(*scan, true))).collect()
}

fn keyboard_modifiers_down() -> Mods {
    let down = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(i32::from(vk.0)) < 0 };
    Mods {
        ctrl: down(VK_CONTROL),
        alt: down(VK_MENU),
        shift: down(VK_SHIFT),
        win: down(VK_LWIN) || down(VK_RWIN),
    }
}

fn return_accepting_key(lease: Option<AcceptLease>, replay: bool, verified_rewrite: Option<&VerifiedRewriteTarget>) {
    let chord = CONTEXT.with(|cell| {
        let mut context = cell.borrow_mut();
        let c = context.as_mut()?;
        let (owned, key, mutated) = c.accept_command.as_ref()?;
        if lease.is_some_and(|l| l != *owned) { return None; }
        if let Some(key) = c.transferred_press.take() {
            // No insertion started. Restore the physical press and its stamp
            // before the ordinary replay driver decides it against the new offer.
            c.keyboard_delay.requeue_transferred_press(key);
            c.accept_command = None;
            c.accept_replay_origin = None;
            return None;
        }
        let consumed = c.shortcut_claim.as_ref().map_or(*mutated, crate::logic::settle_shortcut_claim);
        let same_native = c.accept_target.is_some() && c.accept_target == replay_target();
        let rewrite_proven = c.rewrite_hold.as_ref().is_some_and(|hold| {
            same_native && verified_rewrite.is_some_and(|verified|
                verified.epoch == REWRITE_FOCUS_EPOCH.load(Ordering::Acquire)
                    && crate::logic::same_deferred_rewrite_source(&hold.source, Some(&verified.target), hold.invalidated))
                && !barrier_blocks(c) && c.barrier_input.is_empty()
        });
        let key = (replay && !consumed && same_native && (c.rewrite_hold.is_none() || rewrite_proven)).then_some(*key)
            .and_then(|key| {
                if c.rewrite_hold.is_some() {
                    // Modifier transitions remain physical. Do not release one the
                    // user is holding or inject a different shortcut if an extra is down.
                    crate::logic::shortcut_return_modifiers(key.mods, keyboard_modifiers_down())
                        .map(|mods| Chord::new(key.scan, mods))
                } else {
                    Some(key)
                }
            });
        let await_hint = c.await_hint_replay.map(|(lease, _)| lease).filter(|lease| lease == owned);
        c.accept_command = None;
        c.accept_replay_origin = None;
        c.shortcut_claim = None;
        if key.is_some() && c.native_accept && crate::now_ms().saturating_sub(c.accept_at_ms) > 500 {
            let _ = c.events.send(HookEvent::Notice(HookNotice::AcceptKeyExpired));
            return None;
        }
        if let Some(key) = key.filter(|_| barrier_blocks(c)) {
            // A native draft can appear after the earlier proof. Never queue a
            // Rewrite chord behind that barrier using a now-stale UIA check.
            if c.rewrite_hold.is_some() { return None; }
            if c.barrier_input.is_empty() { c.barrier_target = replay_target(); }
            let mut prefix: Vec<BarrierPacket> = chord_inputs(key).into_iter().map(|mut input| {
                unsafe { input.Anonymous.ki.dwExtraInfo = KEYBOARD_REPLAY_TAG; }
                let key=unsafe{input.Anonymous.ki};
                let scan=crate::logic::normalize_scan_code(key.wScan,key.dwFlags.contains(KEYEVENTF_EXTENDEDKEY));
                // This is a returned accepting chord, not newly held physical
                // input. Its acceptance deadline must not inherit reservation TTL.
                BarrierPacket { input, at_ms: c.accept_at_ms, hit: None, reservation_owned:false, returned_acceptance:true, returned_await_hint:None, modifier_scan:modifier_scan(scan), retained:None,recovery:None }
            }).collect();
            if let Some(last) = prefix.last_mut() {
                // Reaching this packet confirms the whole chord was submitted.
                last.returned_await_hint = await_hint.map(|lease| (lease, key.scan));
            }
            prefix.append(&mut c.barrier_input);
            c.barrier_input = prefix;
            if let Some(b) = c.input_barrier() { b.request_clear(); }
            return None;
        }
        key.map(|key| (key, await_hint))
    });
    if let Some((chord, await_hint)) = chord
        && send_inputs(&chord_inputs(chord)).is_ok()
        && let Some(lease) = await_hint
    {
        CONTEXT.with(|cell| {
            if let Some(c) = cell.borrow_mut().as_mut() {
                c.mark_await_hint_returned(lease, chord.scan);
            }
        });
    }
}

impl Hook {
    pub fn start() -> (Self, mpsc::Receiver<HookEvent>) {
        let (events_tx, events_rx) = mpsc::channel();
        if ACTIVE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            let _ = events_tx.send(HookEvent::State(HookState::Unavailable {
                reason: "only one keyboard hook instance may run in this process".into(),
            }));
            return (
                Self {
                    snapshots: mpsc::channel().0,
                    rewrite_sources: mpsc::channel().0,
                    accept_commands: mpsc::channel().0,
                    publish_lock: Mutex::new(()),
                    next_snapshot: AtomicU64::new(1),
                    thread_id: 0,
                    watchdog: None,
                    hook_thread: None,
                    owns_instance: false,
                    keyboard_delay: Arc::new(KeyboardDelayState::default()),
                    compatibility: Mutex::new(Vec::new()),
                    input_barrier: Arc::new(OnceLock::new()),
                },
                events_rx,
            );
        }
        SHUTDOWN.store(false, Ordering::Release);
        QUIET_REQUESTED.store(false, Ordering::Release);
        for counter in &PREVIEW_BRANCHES { counter.store(0, Ordering::Relaxed); }
        *PREVIEW_ALL_STATE.lock().unwrap_or_else(|e| e.into_inner()) = [0; 9];
        PREVIEW_STATE_DROPPED.store(0, Ordering::Relaxed);
        *LAST_FAILED_PROBE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let keyboard_delay = Arc::new(KeyboardDelayState::default());
        let input_barrier = Arc::new(OnceLock::new());
        let (snapshots_tx, snapshots_rx) = mpsc::channel();
        let (rewrite_sources_tx, rewrite_sources_rx) = mpsc::channel();
        let (accept_tx, accept_rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let hook_events = events_tx.clone();
        let hook_delay = keyboard_delay.clone();
        let hook_barrier = input_barrier.clone();
        let hook_thread = thread::Builder::new()
            .name("writepilot-keyboard-hook".into())
            .spawn(move || hook_thread(snapshots_rx, rewrite_sources_rx, hook_events, hook_delay, hook_barrier, accept_rx, ready_tx));

        let (thread_id, hook_thread) = match hook_thread {
            Ok(handle) => match ready_rx.recv() {
                Ok(Ok(thread_id)) => (thread_id, Some(handle)),
                Ok(Err(_reason)) => {
                    let _ = handle.join();
                    (0, None)
                }
                Err(_) => (0, Some(handle)),
            },
            Err(error) => {
                let _ = events_tx.send(HookEvent::State(HookState::Unavailable {
                    reason: format!("could not start hook thread: {error}"),
                }));
                (0, None)
            }
        };

        let watchdog = match thread::Builder::new()
            .name("writepilot-hook-watchdog".into())
            .spawn(watchdog_thread)
        {
            Ok(thread) => Some(thread),
            Err(error) => {
                let _ = events_tx.send(HookEvent::State(HookState::Unavailable {
                    reason: format!("could not start hook watchdog: {error}"),
                }));
                None
            }
        };
        (
            Self {
                snapshots: snapshots_tx,
                rewrite_sources: rewrite_sources_tx,
                accept_commands: accept_tx,
                publish_lock: Mutex::new(()),
                next_snapshot: AtomicU64::new(1),
                thread_id,
                watchdog,
                hook_thread,
                owns_instance: true,
                keyboard_delay,
                compatibility: Mutex::new(Vec::new()),
                input_barrier,
            },
            events_rx,
        )
    }

    pub fn publish(&self, snapshot: KeySnapshot) {
        self.publish_checked(snapshot, None);
    }

    pub fn set_rewrite_source(&self, source: Option<RewriteSource>) {
        let _ = self.rewrite_sources.send(source);
    }

    /// Pause mouse capture and pass ordinary keys directly when no input is held.
    pub fn set_quiet(&self, quiet: bool) {
        if self.owns_instance && self.thread_id != 0
            && QUIET_REQUESTED.swap(quiet, Ordering::AcqRel) != quiet
        {
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_RECONCILE_MOUSE, WPARAM(0), LPARAM(0)) };
        }
    }

    fn owns_keyboard_capture(&self) -> bool {
        self.owns_instance && self.thread_id != 0 && HOOK_INSTALLED.load(Ordering::Acquire)
    }

    pub fn owns_capture(&self) -> bool {
        self.owns_keyboard_capture()
            && mouse_capture_ok(
                MOUSE_HOOK_INSTALLED.load(Ordering::Acquire),
                QUIET_REQUESTED.load(Ordering::Acquire),
            )
    }

    /// Native drafts hold both keystrokes and clicks while the barrier is active.
    pub fn owns_draft_capture(&self) -> bool {
        draft_capture_available(
            self.owns_keyboard_capture(),
            MOUSE_HOOK_INSTALLED.load(Ordering::Acquire),
        )
    }

    pub fn set_input_barrier(&self, barrier: Arc<dyn crate::InputBarrier>) -> bool {
        if !self.owns_capture() {
            return false;
        }
        let initial_seen = initial_cleanup_transitions(barrier.cleanup_transitions());
        if self.input_barrier.set(RegisteredInputBarrier { barrier, initial_seen }).is_err() {
            return false;
        }
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_RECONCILE_INPUT_BARRIER, WPARAM(0), LPARAM(0)) };
        true
    }

    /// Claim the same generation/target ownership as SendInput. Native mutation
    /// then remains behind the draft barrier until readback completes.
    pub fn claim_native_accept(&self, target: &Target, lease: AcceptLease, cancel: &AcceptCancellation) -> Result<(), InputError> {
        self.claim_accept(target, lease, cancel, true, None)
    }

    /// A shortcut opening has no native draft mutation or its shorter replay deadline.
    pub fn claim_shortcut(&self, target: &Target, lease: AcceptLease) -> Result<(), InputError> {
        let claim = AcceptCancellation::default();
        let verified = self.verify_rewrite_shortcut(target, lease).ok_or(InputError::KeyboardDelayExpired)?;
        let result = self.claim_accept(target, lease, &claim, false, Some(verified.epoch));
        if result.is_ok() && self.accept_lease_valid(lease)
            && verified.epoch == REWRITE_FOCUS_EPOCH.load(Ordering::Acquire) && claim.begin_mutation() {
            return Ok(());
        }
        claim.cancel();
        Err(InputError::KeyboardDelayExpired)
    }

    fn claim_accept(&self, target: &Target, lease: AcceptLease, cancel: &AcceptCancellation, native: bool,
        rewrite_epoch: Option<u64>) -> Result<(), InputError> {
        let (tx, rx) = mpsc::channel();
        self.accept_commands.send(AcceptJob::ClaimNative { target: target.clone(), lease,
            cancel: cancel.clone(), native, rewrite_epoch, reply: tx })
            .map_err(|_| InputError::HookUnavailable)?;
        unsafe { PostThreadMessageW(self.thread_id, WM_ACCEPT_COMMAND, WPARAM(0), LPARAM(0)) }.map_err(|_| InputError::HookUnavailable)?;
        rx.recv_timeout(Duration::from_millis(250)).unwrap_or(Err(InputError::KeyboardDelayExpired))
    }
    /// Only the shared permit's cancellation winner may prove no native input.
    pub fn native_no_input(&self, lease: AcceptLease, cancel: &AcceptCancellation) {
        let (tx, rx) = mpsc::channel();
        if self.accept_commands.send(AcceptJob::NativeNoInput { lease, cancel: cancel.clone(), reply: tx }).is_ok() {
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_ACCEPT_COMMAND, WPARAM(0), LPARAM(0)) };
            let _ = rx.recv_timeout(Duration::from_millis(250));
        }
    }

    pub fn publish_presented(&self, snapshot: KeySnapshot, checks: crate::PresentationChecks) {
        self.publish_checked(snapshot, Some(checks));
    }

    fn publish_checked(&self, snapshot: KeySnapshot, presentations: Option<crate::PresentationChecks>) {
        if !HOOK_INSTALLED.load(Ordering::Acquire) {
            return;
        }
        let _guard = self
            .publish_lock
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let number = self.next_snapshot.fetch_add(1, Ordering::Relaxed);
        let _ = self.snapshots.send(PublishedSnapshot { number, snapshot, presentations });
    }

    pub fn set_compatibility(&self, applications: Vec<String>) {
        *self
            .compatibility
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = applications;
    }

    pub fn delay_user_keyboard(&self) -> KeyboardDelayGuard {
        self.delay_user_keyboard_for(Duration::from_millis(300))
    }

    pub fn delay_user_keyboard_for(&self, duration: Duration) -> KeyboardDelayGuard {
        let generation = self.keyboard_delay.begin_for(duration.as_millis().min(u64::MAX as u128) as u64);
        if self.thread_id != 0 {
            let _ = unsafe {
                PostThreadMessageW(
                    self.thread_id,
                    WM_START_DELAY_TIMER,
                    WPARAM(generation as usize),
                    LPARAM(0),
                )
            };
        }
        KeyboardDelayGuard {
            state: self.keyboard_delay.clone(),
            thread_id: self.thread_id,
            finished: false,
            accept_owner: false,
            generation,
        }
    }

    /// Release the owner started in the hook thread when an AcceptWord/AcceptAll decision was swallowed.
    pub fn release_accept_hold(&self) -> Result<(), InputError> {
        KeyboardDelayGuard {
            state: self.keyboard_delay.clone(),
            thread_id: self.thread_id,
            finished: false,
            accept_owner: true,
            generation: self.keyboard_delay.generation(),
        }
        .finish()
    }

    /// This may wait for UIA, so only the acceptance worker calls it. Recheck the lease
    /// after the potentially slow call, before touching the clipboard.
    pub fn preflight_accept(&self, target: &Target, lease: AcceptLease, cancel: &AcceptCancellation) -> Result<(), InputError> {
        self.check_accept(lease, cancel)?;
        verify_target(target, false)?;
        self.check_accept(lease, cancel)
    }

    pub fn check_accept(&self, lease: AcceptLease, cancel: &AcceptCancellation) -> Result<(), InputError> {
        if self.thread_id == 0 || !HOOK_INSTALLED.load(Ordering::Acquire) { return Err(InputError::HookUnavailable); }
        if !self.keyboard_delay.can_commit_accept(lease, cancel.cancelled(), crate::now_ms()) {
            return Err(InputError::KeyboardDelayExpired);
        }
        Ok(())
    }

    /// No UIA here: enqueue a short hook-thread commit, serialized with expiration/replay.
    pub fn commit_accept(&self, target: &Target, lease: AcceptLease, cancel: &AcceptCancellation,
        input: AcceptInput, clipboard_sequence: Option<u32>) -> AcceptOutcome {
        let inputs = match input {
                    AcceptInput::Text(text) => utf16_key_events(&text).into_iter().map(|(unit, up)| {
                        key_input(unit, if up { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP } else { KEYEVENTF_UNICODE }, INPUT_TAG)
                    }).collect::<Vec<_>>(),
                    AcceptInput::Paste => {
                        let layout_thread = unsafe { GetWindowThreadProcessId(HWND(target.focus as *mut _), None) };
                        let layout = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout(layout_thread) };
                        let scan = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::MapVirtualKeyExW(windows::Win32::UI::Input::KeyboardAndMouse::VK_V.0.into(), windows::Win32::UI::Input::KeyboardAndMouse::MAPVK_VK_TO_VSC_EX, Some(layout)) } as u16;
                        if scan == 0 { return AcceptOutcome::refused(InputError::InputRejected); }
                        chord_inputs(Chord::new(scan, writepilot_core::keys::CTRL))
                    },
                };
        let (tx, rx) = mpsc::channel();
        let job = AcceptJob::Commit { target: target.clone(), lease, cancel: cancel.clone(), inputs, clipboard_sequence, reply: tx };
        if self.accept_commands.send(job).is_err() || unsafe { PostThreadMessageW(self.thread_id, WM_ACCEPT_COMMAND, WPARAM(0), LPARAM(0)) }.is_err() {
            cancel.cancel();
            return AcceptOutcome::refused(InputError::HookUnavailable);
        }
        // Only this worker waits; a timeout is uncertain and must never trigger fallback.
        rx.recv_timeout(Duration::from_secs(2)).unwrap_or_else(|_| {
            cancel.cancel();
            AcceptOutcome { mutation: MutationRisk::Possible, result: Err(InputError::KeyboardDelayExpired) }
        })
    }

    pub fn continue_accept(&self, target: Target, lease: AcceptLease, candidate: KeySnapshot,
        cancel: AcceptCancellation) -> bool {
        self.keyboard_delay.has_buffered_press()
            && self.accept_commands.send(AcceptJob::Continue { target, lease, candidate, cancel }).is_ok()
            && unsafe { PostThreadMessageW(self.thread_id, WM_ACCEPT_COMMAND, WPARAM(0), LPARAM(0)) }.is_ok()
    }

    pub fn start_continuation(&self, lease: AcceptLease) {
        if self.accept_commands.send(AcceptJob::StartContinuation { lease }).is_ok() {
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_ACCEPT_COMMAND, WPARAM(0), LPARAM(0)) };
        }
    }

    pub fn finish_accept(&self, lease: AcceptLease, replay: bool) {
        if self.accept_commands.send(AcceptJob::Finish { lease, replay }).is_ok() {
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_ACCEPT_COMMAND, WPARAM(0), LPARAM(0)) };
        }
    }

    /// Complete deferred Rewrite only after independently verifying the exact editor.
    /// This can wait for UIA and must be called outside the low-level hook thread.
    pub fn finish_rewrite_shortcut(&self, target: &Target, lease: AcceptLease, replay: bool) {
        let verified_target = replay.then(|| self.verify_rewrite_shortcut(target, lease)).flatten();
        if self.accept_commands.send(AcceptJob::FinishRewrite { verified_target, lease, replay }).is_ok() {
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_ACCEPT_COMMAND, WPARAM(0), LPARAM(0)) };
        }
    }

    fn verify_rewrite_shortcut(&self, target: &Target, lease: AcceptLease) -> Option<VerifiedRewriteTarget> {
        let epoch = REWRITE_FOCUS_EPOCH.load(Ordering::Acquire);
        (self.accept_lease_valid(lease)
            && verify_target_in_mode(target, false, Some(epoch)).is_ok()
            && self.accept_lease_valid(lease) && epoch == REWRITE_FOCUS_EPOCH.load(Ordering::Acquire))
            .then(|| VerifiedRewriteTarget { target: target.clone(), epoch })
    }

    pub fn accept_lease_valid(&self, lease: AcceptLease) -> bool {
        self.keyboard_delay.can_commit_accept(lease, false, crate::now_ms())
    }

    pub fn insert_text(&self, text: &str, target: &Target) -> Result<(), InputError> {
        self.insert_text_inner(text, target, false)
    }

    pub fn insert_text_delayed(&self, text: &str, target: &Target) -> Result<(), InputError> {
        self.insert_text_inner(text, target, true)
    }

    fn insert_text_inner(
        &self,
        text: &str,
        target: &Target,
        delay_user_keyboard: bool,
    ) -> Result<(), InputError> {
        if self.thread_id == 0 {
            return Err(InputError::HookUnavailable);
        }
        let events = utf16_key_events(text);
        let mut inputs = Vec::with_capacity(events.len());
        for (unit, key_up) in events {
            let flags = if key_up {
                KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
            } else {
                KEYEVENTF_UNICODE
            };
            inputs.push(key_input(unit, flags, INPUT_TAG));
        }
        let app_name = process_name(target.pid);
        let app_compatibility = self
            .compatibility
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .iter()
            .any(|name| {
                app_name
                    .as_ref()
                    .is_some_and(|app| name.eq_ignore_ascii_case(app))
            });
        verify_target(target, app_compatibility)?;
        if delay_user_keyboard {
            let mut delay = self.delay_user_keyboard();
            let sent = send_text_inputs(&inputs);
            let replay = delay.finish();
            sent?;
            replay?;
            Ok(())
        } else {
            send_text_inputs(&inputs)
        }
    }

    pub fn send_chord(&self, chord: Chord, target: &Target) -> Result<(), InputError> {
        self.send_chord_inner(chord, target, false)
    }

    pub fn send_paste_delayed(&self, target: &Target) -> Result<(), InputError> {
        let thread_id = unsafe { GetWindowThreadProcessId(HWND(target.focus as *mut _), None) };
        let layout = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout(thread_id) };
        let scan = unsafe { windows::Win32::UI::Input::KeyboardAndMouse::MapVirtualKeyExW(windows::Win32::UI::Input::KeyboardAndMouse::VK_V.0.into(), windows::Win32::UI::Input::KeyboardAndMouse::MAPVK_VK_TO_VSC_EX, Some(layout)) } as u16;
        if scan == 0 { return Err(InputError::InputRejected); }
        self.send_chord_inner(Chord::new(scan, writepilot_core::keys::CTRL), target, true)
    }

    fn send_chord_inner(&self, chord: Chord, target: &Target, delayed: bool) -> Result<(), InputError> {
        if self.thread_id == 0 {
            return Err(InputError::HookUnavailable);
        }
        match verify_target(target, false) {
            Ok(()) => {}
            Err(error)
                if super::needs_lightweight_tab_check(
                    &chord,
                    &error,
                    &window_class(HWND(target.focus as *mut _)),
                ) =>
            {
                verify_window_process(target)?;
            }
            Err(error) => return Err(error),
        }
        let mut scans = Vec::with_capacity(5);
        push_modifiers(&mut scans, chord.mods);
        let mut inputs = Vec::with_capacity(scans.len() * 2 + 2);
        for scan in &scans {
            inputs.push(scan_input(*scan, false));
        }
        inputs.push(scan_input(chord.scan, false));
        inputs.push(scan_input(chord.scan, true));
        for scan in scans.iter().rev() {
            inputs.push(scan_input(*scan, true));
        }
        if delayed {
            let mut delay = self.delay_user_keyboard();
            let sent = send_inputs(&inputs);
            let replay = delay.finish();
            sent?;
            replay
        } else {
            send_inputs(&inputs)
        }
    }
}

impl Drop for Hook {
    fn drop(&mut self) {
        if !self.owns_instance {
            return;
        }
        SHUTDOWN.store(true, Ordering::Release);
        if self.thread_id != 0 {
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        }
        if let Some(watchdog) = self.watchdog.take() {
            let _ = watchdog.join();
        }
        if let Some(hook_thread) = self.hook_thread.take() {
            let _ = hook_thread.join();
        }
        ACTIVE.store(false, Ordering::Release);
    }
}

fn hook_thread(
    snapshots: mpsc::Receiver<PublishedSnapshot>,
    rewrite_sources: mpsc::Receiver<Option<RewriteSource>>,
    events: mpsc::Sender<HookEvent>,
    keyboard_delay: Arc<KeyboardDelayState>,
    input_barrier: Arc<OnceLock<RegisteredInputBarrier>>,
    accept_commands: mpsc::Receiver<AcceptJob>,
    ready: mpsc::SyncSender<Result<u32, String>>,
) {
    let _ = unsafe { PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE) };
    let thread_id = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
    HOOK_THREAD_ID.store(thread_id, Ordering::Release);
    HOOK_INSTALLED.store(false, Ordering::Release);
    let mut seen_cleanup = input_barrier.get().map(|registration| {
        initial_cleanup_transitions(registration.barrier.cleanup_transitions())
    });
    CONTEXT.with(|cell| {
        *cell.borrow_mut() = Some(HookContext {
            snapshots,
            rewrite_sources,
            events: events.clone(),
            gate: KeyGate::default(),
            presentations: None,
            modifiers: ModifierState::default(),
            physical_modifiers: ModifierState::default(),
            snapshot_number: 0,
            accept_target: None,
            accept_replay_origin: None,
            accept_command: None,
            await_hint_replay: None,
            transferred_press: None,
            shortcut_claim: None,
            rewrite_hold: None,
            rewrite_key: None,
            rewrite_focus_hook_available: false,
            accept_at_ms: 0,
            native_accept: false,
            keyboard_delay: keyboard_delay.clone(),
            input_barrier: input_barrier.clone(),
            barrier_input: Vec::new(),
            barrier_target: None,
            barrier_replay:BarrierReplayState::default(),recovery_sequence:0,recovery_down:None,popup_intent:crate::logic::PopupIntent::default(),
        })
    });
    let mut hook = match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), None, 0) } {
        Ok(hook) => {
            HOOK_INSTALLED.store(true, Ordering::Release);
            let _ = events.send(HookEvent::State(HookState::Installed));
            Some(hook)
        }
        Err(error) => {
            let _ = events.send(HookEvent::State(HookState::Unavailable {
                reason: format!("SetWindowsHookExW failed: {error}"),
            }));
            None
        }
    };
    let mut mouse_hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0) }.ok();
    let mut mouse_removed_for_quiet = false;
    MOUSE_HOOK_INSTALLED.store(mouse_hook.is_some(), Ordering::Release);
    if mouse_hook.is_none() {
        let _ = events.send(HookEvent::State(HookState::Unavailable { reason: "native draft mouse barrier unavailable".into() }));
    }
    // Negative evidence independent of the field worker and its UIA waits. Providers
    // can omit or delay focus notifications, so only a new exact UIA read is proof.
    let rewrite_focus_hooks = [EVENT_OBJECT_FOCUS, EVENT_SYSTEM_FOREGROUND].map(|event| unsafe {
        SetWinEventHook(event, event, None, Some(rewrite_focus_event), 0, 0,
            windows::Win32::UI::WindowsAndMessaging::WINEVENT_OUTOFCONTEXT)
    });
    CONTEXT.with(|cell| {
        if let Some(c) = cell.borrow_mut().as_mut() {
            c.rewrite_focus_hook_available = rewrite_focus_hooks.iter().all(|hook| !hook.0.is_null());
        }
    });
    let mut report_cleanup = || {
        if let Some(registration) = input_barrier.get() {
            let current = registration.barrier.cleanup_transitions();
            let (seen, changes) = reconcile_cleanup_transitions(
                seen_cleanup.unwrap_or(registration.initial_seen), current,
            );
            seen_cleanup = Some(seen);
            for state in changes.into_iter().flatten() {
                let _ = events.send(HookEvent::Barrier(state));
            }
        }
    };
    report_cleanup();
    // Keep the message pump alive even when the first install fails so the watchdog can retry.
    let _ = ready.send(Ok(thread_id));
    let mut msg = MSG::default();
    loop {
        let result = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if result.0 <= 0 {
            break;
        }
        if msg.message == WM_ACCEPT_COMMAND {
            while let Ok(job) = accept_commands.try_recv() { execute_accept_job(job, &keyboard_delay, thread_id); }
        } else if msg.message == WM_START_DELAY_TIMER {
            let generation = msg.wParam.0 as u64;
            if keyboard_delay.generation() == generation
                && keyboard_delay.active.load(Ordering::Acquire)
            {
                if let Some(timer_id) = keyboard_delay.take_timer_id(generation) {
                    let _ = unsafe { KillTimer(None, timer_id) };
                }
                let timer_id =
                    unsafe { SetTimer(None, 0, keyboard_delay.timer_interval_ms(), None) };
                if timer_id != 0 {
                    keyboard_delay.set_timer_id(generation, timer_id);
                } else if keyboard_delay.expire(generation) && keyboard_delay.take_abort_request() {
                    let _ = unsafe {
                        PostThreadMessageW(
                            thread_id,
                            WM_REPLAY_DELAYED_KEYS,
                            WPARAM(generation as usize),
                            LPARAM(0),
                        )
                    };
                }
            }
        } else if msg.message == WM_TIMER {
            let timer_id = msg.wParam.0;
            let _ = unsafe { KillTimer(None, timer_id) };
            if let Some(generation) = keyboard_delay.take_timer_generation(timer_id)
                && keyboard_delay.expire(generation)
                && keyboard_delay.take_abort_request()
            {
                let _ = unsafe {
                    PostThreadMessageW(
                        thread_id,
                        WM_REPLAY_DELAYED_KEYS,
                        WPARAM(generation as usize),
                        LPARAM(0),
                    )
                };
            }
        } else if msg.message == WM_REINSTALL_HOOK {
            let started = Instant::now();
            HOOK_INSTALLED.store(false, Ordering::Release);
            if let Some(old) = hook.take() {
                let _ = unsafe { UnhookWindowsHookEx(old) };
            }
            match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), None, 0) } {
                Ok(new_hook) => {
                    hook = Some(new_hook);
                    HOOK_INSTALLED.store(true, Ordering::Release);
                    let _ = events.send(HookEvent::State(HookState::Reinstalled {
                        reason: "two consecutive hook probes were not observed".into(),
                        duration_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
                        probe: LAST_FAILED_PROBE.lock().unwrap_or_else(|e| e.into_inner()).take(),
                    }));
                }
                Err(error) => {
                    let _ = events.send(HookEvent::State(HookState::Unavailable {
                        reason: format!("hook reinstall failed: {error}"),
                    }));
                }
            }
        } else if msg.message == WM_INPUT_BARRIER_READY {
            release_barrier_input();
            report_cleanup();
        } else if matches!(msg.message, WM_INPUT_BARRIER_FAILED | WM_RECONCILE_INPUT_BARRIER) {
            report_cleanup();
        } else if msg.message == WM_REPLAY_DELAYED_KEYS {
            if msg.wParam.0 as u64 != keyboard_delay.generation() {
                continue;
            }
            if keyboard_delay.auto_completion() != 0 {
                continue;
            }
            if keyboard_delay.abort_reason().is_some() { return_accepting_key(None, true, None); }
            let result = keyboard_delay.replay(replay_keys);
            let send_failed = match result {
                ReplayResult::Paused { send_failed } => send_failed,
                ReplayResult::Finished { send_failed, overflowed, expired } => {
                    CONTEXT.with(|cell| {
                        if let Some(c) = cell.borrow_mut().as_mut() { c.rewrite_hold = None; }
                    });
                    if let Some(timer_id) = keyboard_delay.take_timer_id(keyboard_delay.generation()) {
                        let _ = unsafe { KillTimer(None, timer_id) };
                    }
                    keyboard_delay.mark_auto_completion(if send_failed { 3 }
                        else if expired { 1 } else if overflowed { 2 } else { 4 });
                    send_failed
                }
            };
            // A replayed Tab owns the unsent suffix now. Unblock the caller of the previous
            // insertion so runtime can handle that Tab; leave capture and its deadline alive.
            keyboard_delay.complete_replay(msg.lParam.0 as u64);
            if send_failed {
                let _ = events.send(HookEvent::Notice(HookNotice::DelayedReplayRejected));
            }
        } else if !matches!(msg.message, WM_QUIT | WM_RECONCILE_MOUSE) {
            let _ = unsafe { TranslateMessage(&msg) };
            let _ = unsafe { DispatchMessageW(&msg) };
        }
        let quiet = QUIET_REQUESTED.load(Ordering::Acquire);
        if msg.message == WM_RECONCILE_MOUSE || (quiet && matches!(msg.message,
            WM_REPLAY_DELAYED_KEYS | WM_START_DELAY_TIMER | WM_INPUT_BARRIER_READY
                | WM_INPUT_BARRIER_FAILED | WM_RECONCILE_INPUT_BARRIER))
        {
            reconcile_mouse_hook(&mut mouse_hook, &mut mouse_removed_for_quiet, &events, quiet);
        }
    }
    if keyboard_delay.active.load(Ordering::Acquire) {
        keyboard_delay.expire(keyboard_delay.generation());
        return_accepting_key(None, true, None);
        let _ = keyboard_delay.replay(replay_keys);
    }
    if let Some(hook) = hook {
        let _ = unsafe { UnhookWindowsHookEx(hook) };
    }
    if let Some(hook) = mouse_hook { let _ = unsafe { UnhookWindowsHookEx(hook) }; }
    for hook in rewrite_focus_hooks {
        if !hook.0.is_null() { let _ = unsafe { UnhookWinEvent(hook) }; }
    }
    MOUSE_HOOK_INSTALLED.store(false, Ordering::Release);
    HOOK_INSTALLED.store(false, Ordering::Release);
    HOOK_THREAD_ID.store(0, Ordering::Release);
    CONTEXT.with(|cell| *cell.borrow_mut() = None);
    let _ = events.send(HookEvent::State(HookState::Stopped));
}

fn reconcile_mouse_hook(
    mouse_hook: &mut Option<HHOOK>,
    removed_for_quiet: &mut bool,
    events: &mpsc::Sender<HookEvent>,
    quiet: bool,
) {
    let busy = quiet && CONTEXT.with(|cell| {
        cell.borrow().as_ref().is_some_and(|context| context.capture_in_flight() || barrier_blocks(context))
    });
    match mouse_hook_action(quiet, mouse_hook.is_some(), busy) {
        MouseHookAction::Keep => {}
        MouseHookAction::Remove => {
            if let Some(installed) = *mouse_hook {
                let result = unsafe { UnhookWindowsHookEx(installed) };
                let removed = result.is_ok();
                if removed || result.is_err_and(|error|
                    error.code() == windows::core::HRESULT::from_win32(ERROR_INVALID_HOOK_HANDLE.0))
                {
                    *mouse_hook = None;
                    *removed_for_quiet = removed;
                    MOUSE_HOOK_INSTALLED.store(false, Ordering::Release);
                }
            }
        }
        MouseHookAction::Install => {
            let started = Instant::now();
            let result = match unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0) } {
                Ok(installed) => {
                    *mouse_hook = Some(installed);
                    MOUSE_HOOK_INSTALLED.store(true, Ordering::Release);
                    Ok(started.elapsed().as_millis() as u64)
                }
                Err(error) => Err(error.to_string()),
            };
            // A failed resume makes the next attempt a recovery.
            let was_removed_for_quiet = std::mem::take(removed_for_quiet);
            if let Some(state) = mouse_hook_install_state(was_removed_for_quiet, result) {
                let _ = events.send(HookEvent::State(state));
            }
        }
    }
}

fn invalidate_rewrite(c: &mut HookContext) {
    if let Some(hold) = &mut c.rewrite_hold {
        if !std::mem::replace(&mut hold.invalidated, true) {
            REWRITE_FOCUS_EPOCH.fetch_add(1, Ordering::AcqRel);
        }
        if let Some(claim) = &c.shortcut_claim {
            claim.cancel_before_mutation();
        }
    }
}

unsafe extern "system" fn rewrite_focus_event(
    _: HWINEVENTHOOK, event: u32, hwnd: HWND, _: i32, _: i32, _: u32, _: u32,
) {
    CONTEXT.with(|cell| {
        let Ok(mut context) = cell.try_borrow_mut() else { return; };
        let Some(c) = context.as_mut() else { return; };
        let Some(hold) = c.rewrite_hold.as_ref() else { return; };
        let native_changed = replay_target() != c.accept_target;
        let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
        if native_changed || event == EVENT_SYSTEM_FOREGROUND || root.0 as isize == hold.source.foreground {
            invalidate_rewrite(c);
        }
    });
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code < 0 {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
    let tag = info.dwExtraInfo;
    if tag == WATCHDOG_TAG {
        PROBE_COUNT.fetch_add(1, Ordering::Release);
        return LRESULT(1);
    }
    // Count all keyboard events before input filtering. A late watchdog probe
    // must not look like typing in the next interval.
    CALLBACK_COUNT.fetch_add(1, Ordering::Relaxed);
    // The replay driver already decided these transitions, including modifiers. Do not
    // decide or capture them twice when SendInput returns through this hook.
    if tag == KEYBOARD_REPLAY_TAG || tag == crate::NATIVE_PREVIEW_INPUT_TAG {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    let own = tag == INPUT_TAG;
    let key_up = info.flags.contains(LLKHF_UP);
    let extended = info.flags.contains(LLKHF_EXTENDED);
    let input_class = classify_hook_input(info.vkCode, info.scanCode, info.flags.0);
    let scan: Scan = if own {
        crate::logic::normalize_scan_code(info.scanCode as u16, extended)
    } else {
        match input_class {
            HookInputClass::Text => 0,
            HookInputClass::Key(scan) | HookInputClass::Modifier(scan) => scan,
        }
    };
    let key_message = wparam.0 as u32;
    let down = !key_up && matches!(key_message, 0x0100 | 0x0104);
    let up = key_up || matches!(key_message, 0x0101 | 0x0105);
    if !down && !up {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }
    if !own && down && !matches!(input_class, HookInputClass::Modifier(_)) {
        // The async state of other keys is current inside the hook (only the key in flight lags); GetKeyState
        // would read this thread's queue, which gets no keyboard messages.
        let win_held = || unsafe { GetAsyncKeyState(i32::from(VK_LWIN.0)) < 0 || GetAsyncKeyState(i32::from(VK_RWIN.0)) < 0 };
        CONTEXT.with(|cell| {
            let Ok(mut context) = cell.try_borrow_mut() else { return; };
            if let Some(c) = context.as_mut() {
                c.modifiers.resync_win(win_held);
                c.physical_modifiers.resync_win(win_held);
            }
        });
    }
    if !own && matches!(input_class,HookInputClass::Modifier(_)) {
        CONTEXT.with(|cell| {
            let Ok(mut context)=cell.try_borrow_mut() else{return;};
            if let Some(context)=context.as_mut() {
                let mods=context.physical_modifiers.mods();
                context.physical_modifiers.update(KeyEvent{scan,numpad:numpad_key(info.vkCode),down,mods,own:false});
            }
        });
    }

    // Deferred Rewrite owns only its original key pair, even after its lease
    // ends. Other physical input keeps the ordinary native draft precautions.
    if !own && CONTEXT.with(|cell| {
        let Ok(mut context) = cell.try_borrow_mut() else { return false; };
        let Some(c) = context.as_mut() else { return false; };
        if c.rewrite_key.is_some() {
            let now = crate::now_ms();
            if crate::logic::consume_deferred_rewrite_transition(&mut c.rewrite_key, scan, down, now) {
                let _ = c.gate.decide(KeyEvent { scan, down, numpad: numpad_key(info.vkCode),
                    mods: c.modifiers.mods(), own: false }, now);
                return true;
            }
        }
        if c.rewrite_hold.is_some() && down && !matches!(input_class, HookInputClass::Modifier(_)) {
            invalidate_rewrite(c);
            c.gate.publish(KeySnapshot::default());
            let generation = c.keyboard_delay.generation();
            if c.keyboard_delay.expire(generation) && c.keyboard_delay.take_abort_request() {
                let _ = unsafe { PostThreadMessageW(HOOK_THREAD_ID.load(Ordering::Acquire),
                    WM_REPLAY_DELAYED_KEYS, WPARAM(generation as usize), LPARAM(0)) };
            }
        }
        false
    }) {
        return LRESULT(1);
    }

    if !own && matches!(info.vkCode,0x1b|0x73) {
        CONTEXT.with(|cell|{
            let Ok(mut cell)=cell.try_borrow_mut() else{return;};let Some(c)=cell.as_mut() else{return;};
            let mods=c.physical_modifiers.mods();
            let enabled=c.input_barrier().is_some_and(|b|b.active()&&b.hold_modifiers());
            let target = if enabled || !QUIET_REQUESTED.load(Ordering::Acquire) { replay_target() } else { None };
            if let Some(target)=c.popup_intent.observe(info.vkCode,down,mods,target,enabled)
                && let Some(b)=c.input_barrier(){b.request_popup_dismiss(target.foreground,target.pid);}
        });
    }
    // The hook, not the worker's active flag, owns the last drain. New physical
    // transitions stay behind older packets until that drain runs on this thread.
    let pending_barrier = !own && CONTEXT.with(|cell| {
        let Ok(mut cell) = cell.try_borrow_mut() else { return false; };
        let Some(c) = cell.as_mut() else { return false; };
        if c.barrier_input.is_empty() || replay_target() != c.barrier_target { return false; }
        let mods = c.modifiers.mods();
        let reserved = c.barrier_input.iter().any(|packet|packet.reservation_owned);
        if !reserved && (matches!(scan, 0x38 | 0xE038 | 0xE05B | 0xE05C) || mods.win || (mods.alt && matches!(scan, 0x0F | 0x01))) { return false; }
        c.modifiers.update(KeyEvent { scan, numpad: numpad_key(info.vkCode), down, mods, own: false });
        let mut input = if input_class == HookInputClass::Text {
            key_input(info.scanCode as u16, if up { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP } else { KEYEVENTF_UNICODE }, KEYBOARD_REPLAY_TAG)
        } else { virtual_key_input(info.vkCode as u16, if up { KEYEVENTF_KEYUP } else { Default::default() }) };
        unsafe { input.Anonymous.ki.dwExtraInfo = KEYBOARD_REPLAY_TAG; }
        hold_barrier_input(c, input, None,Some(scan),crate::logic::retained_reservation_key(info.vkCode,mods,up));
        true
    });
    if pending_barrier { return LRESULT(1); }

    if !own && input_class == HookInputClass::Text {
        let held = CONTEXT.with(|cell| {
            let Ok(mut cell) = cell.try_borrow_mut() else { return false; };
            let Some(c) = cell.as_mut() else { return false; };
            if !barrier_blocks(c) { return false; }
            let mut input = if info.vkCode == 0xE7 {
                key_input(info.scanCode as u16, if up { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP } else { KEYEVENTF_UNICODE }, KEYBOARD_REPLAY_TAG)
            } else {
                virtual_key_input(info.vkCode as u16, if up { KEYEVENTF_KEYUP } else { Default::default() })
            };
            unsafe { input.Anonymous.ki.dwExtraInfo = KEYBOARD_REPLAY_TAG; }
            hold_barrier_input(c, input, None,None,None);
            true
        });
        if held { return LRESULT(1); }
        CONTEXT.with(|cell| {
            let Ok(mut context) = cell.try_borrow_mut() else {
                return;
            };
            let Some(context) = context.as_mut() else {
                return;
            };
            update_gate(context);
            if down {
                context.gate.text_passed();
                if !context.quiet_keyboard() {
                    crate::request_panel_clear_for_target(context.presentations.as_ref(),
                        replay_target().map(|t| (t.foreground, t.focus, t.pid)));
                }
                // Foreign Unicode input is not buffered as physical scans. It changes the
                // document, so an in-flight preflight may no longer commit its old text.
                let generation = context.keyboard_delay.generation();
                if context.keyboard_delay.expire(generation) && context.keyboard_delay.take_abort_request() {
                    let _ = unsafe { PostThreadMessageW(HOOK_THREAD_ID.load(Ordering::Acquire), WM_REPLAY_DELAYED_KEYS, WPARAM(generation as usize), LPARAM(0)) };
                }
                let _ = context.events.send(HookEvent::KeyPassed {
                    at_ms: crate::now_ms(),
                });
            }
        });
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    }

    let mut request_delay_replay = false;
    let mut replay_generation = 0u64;
    let should_swallow = CONTEXT.with(|cell| {
        let Ok(mut context) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(context) = context.as_mut() else {
            return false;
        };
        let event = KeyEvent {
            scan,
            numpad: numpad_key(info.vkCode),
            down,
            mods: context.modifiers.mods(),
            own,
        };
        update_gate(context);
        let now = crate::now_ms();
        if context.quiet_keyboard() {
            context.modifiers.update(event);
            let (decision, rewrite_pass) = decide_quiet_key(&mut context.gate, event, now);
            if let Some(reason) = rewrite_pass {
                let _ = context.events.send(HookEvent::RewriteKeyPassed(reason));
            }
            if matches!(decision, Decision::Pass) {
                if let Some(observation) = crate::passed_key_event(event, now) {
                    let _ = context.events.send(observation);
                }
                return false;
            }
            return dispatch_decision(context, event, decision, None);
        }
        // These physical transitions must escape before acceptance's existing
        // queue, including an expired queue waiting for a stuck native provider.
        let changing_app = matches!(event.scan, 0x38 | 0xE038 | 0xE05B | 0xE05C)
            || event.mods.win || (event.mods.alt && matches!(event.scan, 0x0F | 0x01));
        let outside_draft = context.input_barrier().is_some_and(|b| b.active()) && !barrier_blocks(context);
        let hold_modifiers=context.input_barrier().is_some_and(|b|b.active()&&b.hold_modifiers()) && !outside_draft;
        if !own && ((changing_app && !hold_modifiers) || outside_draft) && context.input_barrier().is_some_and(|b| b.active()) {
            context.modifiers.update(event);
            if let Some(b) = context.input_barrier() { b.request_clear(); }
            context.gate.publish(KeySnapshot::default());
            return dispatch_decision(context, event, Decision::Pass, None);
        }
        let deferred_rewrite = context.rewrite_hold.is_some();
        let replay_stamp = if !own && !deferred_rewrite && context.keyboard_delay.active.load(Ordering::Acquire) {
            if context.accept_target.is_none() {
                context.gate.publish(Default::default());
            }
            context.accept_target.map(|target| {
                let current_target = replay_target();
                if current_target != Some(target) {
                    context.gate.publish(Default::default());
                }
                let visibility = presentation_visibility(context, current_target);
                crate::logic::capture_replay_stamp(context.gate.snapshot(), now, target,
                    visibility.offered.then_some(visibility.offered_end), context.accept_replay_origin, current_target)
            })
        } else { None };
        if !own && !deferred_rewrite && context.keyboard_delay.record(BufferedKey {
            scan, down, numpad: event.numpad, extended, replay: replay_stamp,
        }) {
            if is_accept_all_down(context, event) {
                PREVIEW_BRANCHES[3].fetch_add(1, Ordering::Relaxed);
                observe_all(context, event, presentation_visibility(context, replay_target()).offered, false);
            }
            request_delay_replay = context.keyboard_delay.take_abort_request();
            replay_generation = context.keyboard_delay.generation();
            return true;
        }
        context.modifiers.update(event);
        if own {
            let _ = crate::logic::process_key(&mut context.gate, event);
            return false;
        }
        let target = replay_target();
        let visibility = presentation_visibility(context, target);
        let shown = visibility.offered.then_some(visibility.offered_end);
        observe_all(context, event, visibility.offered, false);
        let decision = if deferred_rewrite { Decision::Pass } else {
            crate::logic::observe_rewrite_front(&mut context.gate, event, target);
            context.gate.decide_with_visibility(event, now, visibility)
        };
        context.report_pending_rewrite_pass();
        observe_all_decision(context, event, &decision);
        // Switching away cannot submit the draft in its source field. Keep the OS
        // escape path usable even when a native provider is not answering.
        if !own && !hold_modifiers && (event.mods.win || (event.mods.alt && matches!(event.scan, 0x0F | 0x01))) {
            if let Some(b) = context.input_barrier() { b.request_clear(); }
            context.gate.publish(KeySnapshot::default());
            return dispatch_decision(context, event, Decision::Pass, None);
        }
        let accepting = matches!(&decision, Decision::Swallow(Some(writepilot_core::keys::Command::AcceptWord { .. }
            | writepilot_core::keys::Command::AcceptAll { .. })));
        let barrier = context.input_barrier();
        if !own && barrier_blocks(context)
            && (!accepting || barrier.is_some_and(|b| b.clearing()))
            && (!matches!(input_class, HookInputClass::Modifier(_)) || hold_modifiers || !context.barrier_input.is_empty()) {
            if matches!(decision, Decision::Swallow(_)) && !accepting {
                // A held key's up/repeat is swallowed without a command. It sends
                // nothing to the host and must not cancel a newly drawn remainder.
                if matches!(decision, Decision::Swallow(Some(_))) {
                    PREVIEW_BRANCHES[1].fetch_add(1, Ordering::Relaxed);
                    if let Some(b) = context.input_barrier() { b.request_clear(); }
                } else { PREVIEW_BRANCHES[0].fetch_add(1, Ordering::Relaxed); }
                return dispatch_decision(context, event, decision, shown);
            }
            PREVIEW_BRANCHES[2].fetch_add(1, Ordering::Relaxed);
            let mut input = virtual_key_input(info.vkCode as u16, if up { KEYEVENTF_KEYUP } else { Default::default() });
            unsafe { input.Anonymous.ki.dwExtraInfo = KEYBOARD_REPLAY_TAG; }
            hold_barrier_input(context, input, None,Some(event.scan),
                matches!(decision,Decision::Pass).then(||crate::logic::retained_reservation_key(info.vkCode,event.mods,up)).flatten());
            return true;
        }
        dispatch_decision(context, event, decision, shown)
    });
    if request_delay_replay {
        let thread_id = HOOK_THREAD_ID.load(Ordering::Acquire);
        if thread_id != 0 {
            let _ = unsafe {
                PostThreadMessageW(
                    thread_id,
                    WM_REPLAY_DELAYED_KEYS,
                    WPARAM(replay_generation as usize),
                    LPARAM(0),
                )
            };
        }
    }
    if should_swallow {
        LRESULT(1)
    } else {
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }
}

fn hold_barrier_input(c: &mut HookContext, input: INPUT, hit: Option<(isize, windows::Win32::Foundation::POINT)>, scan:Option<Scan>,retained:Option<bool>) {
    if c.barrier_input.is_empty() {
        c.barrier_target = replay_target();
        c.gate.publish(KeySnapshot::default());
        let _ = c.events.send(HookEvent::KeyPassed { at_ms: crate::now_ms() });
    }
    // A bounded queue fails closed until cleanup. Never auto-replay Enter/a click
    // just because the usual accepting-key hold deadline elapsed.
    // The hook owns the final drain after native cleanup. Keys arriving in that
    // interval remain behind the reservation's existing physical packets.
    let reservation_owned=c.input_barrier().is_some_and(|b|b.hold_modifiers())
        || c.barrier_input.iter().any(|packet|packet.reservation_owned);
    let fits=c.barrier_input.len()<512;
    let already_failed=c.barrier_replay.overflowed;
    c.barrier_replay.observe(scan,fits);
    if fits { c.barrier_input.push(BarrierPacket { input, at_ms: crate::now_ms(), hit, reservation_owned, returned_acceptance:false, returned_await_hint:None, modifier_scan:scan.and_then(modifier_scan),retained,recovery:None }); }
    else if !already_failed {
        let _ = c.events.send(HookEvent::Notice(HookNotice::BarrierOverflow));
    }
    if let Some(b) = c.input_barrier() {
        let retaining=fits && !c.barrier_replay.overflowed && c.barrier_input.iter().all(|p|p.retained.is_some());
        if !retaining || !b.retain_input(){b.request_clear();}
    }
    if c.input_barrier().is_none_or(|b| !b.active()) { wake_input_barrier(); }
}

fn barrier_blocks(c: &HookContext) -> bool {
    let Some(b) = c.input_barrier().filter(|b| b.active()) else { return false; };
    let matches = replay_target().is_some_and(|t| b.blocks(t.foreground, t.focus, t.pid));
    if !matches { b.request_clear(); }
    matches
}

fn release_barrier_input() {
    CONTEXT.with(|cell| {
        let mut cell = cell.borrow_mut();
        let Some(c) = cell.as_mut() else { return; };
        if let Some(barrier)=c.input_barrier().cloned().filter(|b|b.active()) {
            loop {
                if barrier.clearing(){
                    // A guardian permit is bound to this complete plain-left
                    // pair and exact source hit, not to every click in a box.
                    let latest=c.barrier_input.iter().rev().find_map(|p|p.recovery);
                    let pair=c.barrier_input.iter().filter_map(|p|p.recovery.filter(|seq|Some(*seq)==latest).map(|seq|(seq,p))).collect::<Vec<_>>();
                    if let [(seq,down),(up_seq,up)]=pair.as_slice() {
                        if seq==up_seq && let Some((hit,point))=down.hit
                            && up.hit.is_some_and(|(h,p)|h==hit && p==point)
                            && replay_target()==c.barrier_target && c.barrier_target.is_some()
                            && unsafe{windows::Win32::UI::WindowsAndMessaging::WindowFromPoint(point)}.0 as isize==hit
                            && unsafe{windows::Win32::UI::WindowsAndMessaging::GetAncestor(HWND(hit as *mut _),windows::Win32::UI::WindowsAndMessaging::GA_ROOT)}.0 as isize==c.barrier_target.unwrap().foreground
                            && barrier.take_recovery_click(*seq,point.x,point.y) {
                            let inputs=[down.input,up.input];
                            let stale=std::mem::take(&mut c.barrier_input);
                            let _=barrier.take_focus_invalidation();
                            let release=INPUT{r#type:INPUT_MOUSE,Anonymous:INPUT_0{mi:windows::Win32::UI::Input::KeyboardAndMouse::MOUSEINPUT{
                                dwFlags:windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_LEFTUP,dwExtraInfo:KEYBOARD_REPLAY_TAG,..Default::default()
                            }}};
                            let pair_result=crate::logic::recovery_pair(
                                ||unsafe{SendInput(&inputs,std::mem::size_of::<INPUT>() as i32)},
                                ||unsafe{SendInput(std::slice::from_ref(&release),std::mem::size_of::<INPUT>() as i32)});
                            if pair_result!=crate::logic::RecoveryPairResult::Complete {
                                let _=c.events.send(HookEvent::Notice(HookNotice::RecoveryClickFailed));
                            }
                            // Suppress keyboard actions from the sibling logical
                            // field; never return an old Enter into the source.
                            let releases:Vec<INPUT>=stale.into_iter().filter(|p|p.input.r#type==INPUT_KEYBOARD
                                && unsafe{p.input.Anonymous.ki.dwFlags.contains(KEYEVENTF_KEYUP)}
                                && p.modifier_scan.is_some_and(|s|released_modifier(s,&c.physical_modifiers))).map(|p|p.input).collect();
                            if !releases.is_empty(){unsafe{SendInput(&releases,std::mem::size_of::<INPUT>() as i32)};}
                            c.barrier_replay=BarrierReplayState::default();c.barrier_target=None;c.recovery_down=None;
                            c.gate.publish(KeySnapshot::default());
                            let _=c.events.send(HookEvent::Notice(HookNotice::SiblingActionsSuppressed));
                            barrier.request_clear();
                        }
                    }
                    return;
                }
                let Some(packet)=c.barrier_input.first() else {
                    barrier.retained_idle();c.barrier_target=None;return;
                };
                let Some(changing)=packet.retained else {barrier.request_clear();return;};
                if replay_target()!=c.barrier_target || c.barrier_target.is_none() || c.barrier_replay.overflowed {
                    barrier.request_clear();return;
                }
                if !barrier.retained_permit(changing){return;}
                let mut packet=c.barrier_input.remove(0);
                let count=unsafe{SendInput(std::slice::from_ref(&packet.input),std::mem::size_of::<INPUT>() as i32)};
                if count!=1 {
                    // A single rejected packet has not mutated anything. Keep it
                    // for the ordinary exactly-once drain after full cleanup.
                    packet.retained=None;c.barrier_input.insert(0,packet);barrier.request_clear();return;
                }
                barrier.retained_delivered(changing);
                let _=c.events.send(HookEvent::KeyPassed{at_ms:crate::now_ms()});
                if changing{return;}
            }
        }
        let invalidated=c.input_barrier().is_some_and(|b|b.take_focus_invalidation());
        let mut held = std::mem::take(&mut c.barrier_input);
        if invalidated {
            held.retain(|p|p.input.r#type!=INPUT_KEYBOARD || (unsafe{p.input.Anonymous.ki.dwFlags.contains(KEYEVENTF_KEYUP)}
                && p.modifier_scan.is_some_and(|s|released_modifier(s,&c.physical_modifiers))));
            c.gate.publish(KeySnapshot::default());
            let _=c.events.send(HookEvent::Notice(HookNotice::BarrierFieldChanged));
        }
        let replay_state=std::mem::take(&mut c.barrier_replay);
        if !held.is_empty() {
            let released_at=crate::now_ms();
            // An expired accepting chord may be omitted without throwing away
            // newer physical input queued behind it during renderer recovery.
            // One time sample keeps every transition of its chord together at
            // the deadline instead of expiring midway through this iteration.
            let timely = held.iter().filter(|p|!p.returned_acceptance)
                .all(|p| crate::barrier_packet_replayable(released_at.saturating_sub(p.at_ms),p.reservation_owned));
            let same_hit = held.iter().all(|p| p.hit.is_none_or(|(hwnd, point)| unsafe {
                windows::Win32::UI::WindowsAndMessaging::WindowFromPoint(point).0 as isize == hwnd
            }));
            let usable:Vec<&BarrierPacket>=held.iter().filter(|p|!p.returned_acceptance
                || crate::barrier_packet_replayable(released_at.saturating_sub(p.at_ms),false)).collect();
            let packets:Vec<INPUT>=usable.iter().map(|p|p.input).collect();
            if replay_target() == c.barrier_target && c.barrier_target.is_some() && timely && same_hit && !replay_state.overflowed {
                let sent = unsafe { SendInput(&packets, std::mem::size_of::<INPUT>() as i32) };
                for (lease, scan) in usable.iter().take(sent as usize).filter_map(|p| p.returned_await_hint) {
                    c.mark_await_hint_returned(lease, scan);
                }
                if sent as usize != packets.len() {
                    let _ = c.events.send(HookEvent::Notice(HookNotice::BarrierReplayRejected));
                }
                let _ = c.events.send(HookEvent::KeyPassed { at_ms: crate::now_ms() });
            } else {
                // Modifier releases whose downs reached the host may not be lost.
                let releases: Vec<INPUT> = if replay_state.overflowed {
                    // The terminal up may be the packet that did not fit. Never
                    // replay a truncated prefix; release only observed modifiers
                    // that are now physically up, including that omitted tail.
                    replay_state.releases(&c.physical_modifiers).into_iter().map(|scan|{
                        let mut input=scan_input(scan,true);
                        unsafe{input.Anonymous.ki.dwExtraInfo=KEYBOARD_REPLAY_TAG;}
                        input
                    }).collect()
                } else {usable.into_iter().filter(|p| {
                    if p.input.r#type != INPUT_KEYBOARD { return false; }
                    let key = unsafe { p.input.Anonymous.ki };
                    key.dwFlags.contains(KEYEVENTF_KEYUP) && p.modifier_scan.is_some_and(|scan|released_modifier(scan,&c.physical_modifiers))
                }).map(|p|p.input).collect()};
                if !releases.is_empty() { unsafe { SendInput(&releases, std::mem::size_of::<INPUT>() as i32); } }
                let notice = if replay_state.overflowed {
                    HookNotice::BarrierBatchIncomplete
                } else {
                    HookNotice::BarrierInputStale
                };
                let _ = c.events.send(HookEvent::Notice(notice));
            }
            c.barrier_target = None;
        }
    });
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    use windows::Win32::UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*};
    if code < 0 { return unsafe { CallNextHookEx(None, code, wparam, lparam) }; }
    let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
    if info.dwExtraInfo == KEYBOARD_REPLAY_TAG { return unsafe { CallNextHookEx(None, code, wparam, lparam) }; }
    if let Some(event) = crate::scroll_event(wparam.0 as u32, info.dwExtraInfo, crate::now_ms) {
        CONTEXT.with(|cell| {
            if let Ok(context) = cell.try_borrow()
                && let Some(context) = context.as_ref()
            {
                let _ = context.events.send(event);
            }
        });
    }
    let Some(flags) = crate::mouse_barrier_flags(wparam.0 as u32).map(MOUSE_EVENT_FLAGS) else {
        return unsafe { CallNextHookEx(None, code, wparam, lparam) };
    };
    let held = CONTEXT.with(|cell| {
        let Ok(mut cell) = cell.try_borrow_mut() else { return false; };
        let Some(c) = cell.as_mut() else { return false; };
        // A click can change Chromium's focused editor without changing its HWND.
        if matches!(wparam.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN) {
            invalidate_rewrite(c);
        }
        if !barrier_blocks(c) && (c.barrier_input.is_empty() || replay_target() != c.barrier_target) { return false; }
        let hit = unsafe { WindowFromPoint(info.pt) };
        let root = unsafe { GetAncestor(hit, GA_ROOT) };
        let mut hit_pid = 0;
        unsafe { GetWindowThreadProcessId(root, Some(&mut hit_pid)); }
        if replay_target().is_some_and(|t| root.0 as isize != t.foreground && hit_pid != t.pid) {
            if let Some(b) = c.input_barrier() { b.request_clear(); }
            c.gate.publish(KeySnapshot::default());
            return false;
        }
        let x = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
        let y = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
        let width = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) }.max(2);
        let height = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) }.max(2);
        let input = INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT {
            dx: (((info.pt.x - x) as i64 * 65535) / (width - 1) as i64).clamp(0, 65535) as i32,
            dy: (((info.pt.y - y) as i64 * 65535) / (height - 1) as i64).clamp(0, 65535) as i32,
            mouseData: crate::mouse_barrier_data(info.mouseData),
            dwFlags: flags | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_MOVE,
            time: 0, dwExtraInfo: KEYBOARD_REPLAY_TAG,
        }}};
        let mods=c.physical_modifiers.mods();
        let plain=!mods.ctrl && !mods.alt && !mods.win && !mods.shift;
        let recovery=if plain && flags==MOUSEEVENTF_LEFTDOWN {
            c.recovery_sequence=c.recovery_sequence.wrapping_add(1).max(1);
            let sequence=c.recovery_sequence;c.recovery_down=Some((sequence,hit.0 as isize,info.pt));Some((sequence,false))
        }else if plain && flags==MOUSEEVENTF_LEFTUP {
            c.recovery_down.take().filter(|(_,h,p)|*h==hit.0 as isize && *p==info.pt).map(|(sequence,_,_)|(sequence,true))
        }else{c.recovery_down=None;None};
        let count=c.barrier_input.len();
        hold_barrier_input(c, input, Some((hit.0 as isize, info.pt)),None,None);
        if c.barrier_input.len()>count && let Some((sequence,complete))=recovery {
            c.barrier_input.last_mut().unwrap().recovery=Some(sequence);
            if complete && let Some(b)=c.input_barrier(){b.request_recovery_click(sequence,info.pt.x,info.pt.y);}
        }
        true
    });
    if held { LRESULT(1) } else { unsafe { CallNextHookEx(None, code, wparam, lparam) } }
}

/// Runs only on the hook thread. The common replay driver invokes this once per transition,
/// pausing immediately after an accepted Tab rather than sending its remaining tail again.
fn replay_keys(events: &[BufferedKey], abort: bool) -> bool {
    for key in events {
        let swallow = CONTEXT.with(|cell| {
            let mut context = cell.borrow_mut();
            let Some(context) = context.as_mut() else { return false };
            update_gate(context);
            let target = replay_target();
            let await_hint = context.await_hint_replay
                .filter(|(lease, _)| lease.generation == context.keyboard_delay.generation())
                .map(|(_, replay)| replay);
            match replay_focus(key, target, &context.physical_modifiers, context.rewrite_hold.is_some(), await_hint) {
                ReplayFocus::Suppress=>{
                    context.gate.publish(Default::default());
                    let _=context.events.send(HookEvent::Notice(HookNotice::DelayedKeyTargetChanged));
                    return true;
                },
                ReplayFocus::ReleaseModifier=>{
                    let mods=context.modifiers.mods();
                    context.modifiers.update(KeyEvent{scan:key.scan,numpad:key.numpad,down:false,mods,own:false});
                    context.gate.publish(Default::default());
                    return false;
                },
                ReplayFocus::Current=>{},
            }
            let replay_stamp = await_hint.map_or(key.replay, |replay| replay.replay_stamp(key.replay));
            let event = KeyEvent { scan: key.scan, numpad: key.numpad, down: key.down,
                mods: context.modifiers.mods(), own: false };
            context.modifiers.update(event);
            let swallow = if abort {
                // Drop suggestion state so no new acceptance prolongs the queue.
                // Rewrite's commands and paired transitions need no keyboard hold.
                context.gate.publish(Default::default());
                crate::logic::observe_rewrite_front(&mut context.gate, event, target);
                let now = crate::now_ms();
                let decision = context.gate.decide(event, now);
                context.report_pending_rewrite_pass();
                if matches!(decision, Decision::Swallow(_)) {
                    dispatch_decision(context, event, decision, None)
                } else {
                    if event.down {
                        let _ = context.events.send(HookEvent::KeyPassed { at_ms: now });
                    }
                    false
                }
            } else {
                let target = replay_target();
                let visibility = presentation_visibility(context, target);
                observe_all(context, event, visibility.offered, true);
                let decision = crate::logic::decide_replayed_key_with_visibility(&mut context.gate, event, replay_stamp,
                    target, crate::now_ms(), visibility);
                context.report_pending_rewrite_pass();
                observe_all_decision(context, event, &decision);
                dispatch_decision(context, event, decision, visibility.offered.then_some(visibility.offered_end))
            };
            // Decide before cancelling a native draft: a swallowed Tab-up or a
            // valid next accepting key does not write into the host document.
            // Only a packet that will actually pass is held for exact cleanup.
            let target = replay_target();
            let pending = !context.barrier_input.is_empty() && target == context.barrier_target;
            if !swallow && (barrier_blocks(context) || pending) {
                if !replay_target_matches(key.replay, target, await_hint) {
                    let _ = context.events.send(HookEvent::Notice(HookNotice::BarrierKeyTargetChanged));
                    return true;
                }
                for input in replay_inputs(std::slice::from_ref(key)) {
                    let queued = context.barrier_input.len();
                    hold_barrier_input(context, input, None,Some(key.scan),
                        crate::logic::retained_reservation_scan(key.scan,key.numpad,event.mods,key.down));
                    if context.barrier_input.len() > queued && let Some(packet) = context.barrier_input.last_mut() {
                        // Keep the physical key's original age. A missing stamp
                        // cannot authorize a fresh action after an unknown delay.
                        packet.at_ms = replay_stamp.map(|stamp| stamp.at_ms)
                            .unwrap_or_else(|| crate::now_ms().saturating_sub(501));
                    }
                }
                true
            } else { swallow }
        });
        if !swallow && send_inputs(&replay_inputs(std::slice::from_ref(key))).is_err() {
            return false;
        }
    }
    true
}

fn presentation_visibility(context: &HookContext, target: Option<ReplayTarget>) -> writepilot_core::keys::PresentationVisibility {
    context.presentations.as_ref().map_or(writepilot_core::keys::PresentationVisibility::ALL, |checks|
        target.map_or(writepilot_core::keys::PresentationVisibility::NONE,
            |t| checks.visibility_for(t.foreground, t.focus, t.pid)))
}

fn dispatch_decision(context: &mut HookContext, event: KeyEvent, decision: Decision, shown: Option<usize>) -> bool {
    let rewrite = matches!(&decision, Decision::Swallow(Some(writepilot_core::keys::Command::RecheckRewrite { .. })));
    let target = rewrite.then(replay_target).flatten();
    let rewrite_source = if rewrite {
        let source = context.presentations.as_ref().and_then(|checks| checks.target.as_ref()).filter(|source|
            !context.keyboard_delay.active.load(Ordering::Acquire)
                && context.rewrite_focus_hook_available && MOUSE_HOOK_INSTALLED.load(Ordering::Acquire)
                && !source.element_id.is_empty()
                && target == Some(ReplayTarget { foreground: source.foreground, focus: source.focus, pid: source.pid }));
        let Some(source) = source else {
            // KeyGate had consumed the down already. Restore its paired up before
            // leaving this specific shortcut to its actual foreground application.
            let _ = context.gate.decide(KeyEvent { down: false, ..event }, crate::now_ms());
            let _ = context.events.send(HookEvent::RewriteKeyPassed(writepilot_core::keys::RewritePass::RecheckUnavailable));
            return dispatch_decision(context, event, Decision::Pass, None);
        };
        Some(source.clone())
    } else {
        None
    };
    if let Some(generation) = begin_accept_hold_for_decision(&context.keyboard_delay, &decision) {
        context.accept_target = if rewrite { target } else { replay_target() };
        let lease = context.keyboard_delay.accept_lease();
        context.accept_command = Some((lease, Chord::new(event.scan, event.mods), false));
        context.await_hint_replay = matches!(&decision,
            Decision::Swallow(Some(writepilot_core::keys::Command::AwaitHint { .. })))
            .then_some((lease, AwaitHintReplay::Source(context.accept_target)));
        context.shortcut_claim = None;
        if let Some(source) = rewrite_source.clone() {
            context.rewrite_hold = Some(RewriteHold { source, invalidated: false });
            context.rewrite_key = Some((event.scan, crate::now_ms()));
        }
        context.accept_at_ms = crate::now_ms();
        let visibility = presentation_visibility(context, context.accept_target);
        // A newer frame can be confirmed after KeyGate made this decision.
        let origin_shown = visibility.offered.then_some(visibility.offered_end)
            .zip(shown).map(|(current, decided)| current.min(decided));
        context.accept_replay_origin = crate::logic::acceptance_replay_origin(context.gate.snapshot(),
            &decision, context.accept_at_ms, context.accept_target, origin_shown);
        context.native_accept = false;
        let thread_id = HOOK_THREAD_ID.load(Ordering::Acquire);
        if thread_id != 0 {
            let _ = unsafe { PostThreadMessageW(thread_id, WM_START_DELAY_TIMER,
                WPARAM(generation as usize), LPARAM(0)) };
        }
    }
    match decision {
        Decision::Swallow(command) => {
            if let Some(command) = command {
                let event = if matches!(command, writepilot_core::keys::Command::RecheckRewrite { .. }) {
                    HookEvent::RewriteCheck { source: rewrite_source, lease: context.keyboard_delay.accept_lease() }
                } else if matches!(command, writepilot_core::keys::Command::AcceptWord { .. }
                    | writepilot_core::keys::Command::AcceptAll { .. } | writepilot_core::keys::Command::Pick { .. }
                    | writepilot_core::keys::Command::AwaitHint { .. }) {
                    HookEvent::AcceptCommand { snapshot: context.snapshot_number, command, lease: context.keyboard_delay.accept_lease() }
                } else { HookEvent::Command { snapshot: context.snapshot_number, command } };
                let _ = context.events.send(event);
            }
            true
        }
        Decision::Pass => {
            if let Some(observation) = crate::observe_passed_key(context.presentations.as_ref(), event,
                replay_target().map(|t| (t.foreground, t.focus, t.pid)), crate::now_ms()) {
                let _ = context.events.send(observation);
            }
            false
        }
    }
}

fn replay_target() -> Option<ReplayTarget> {
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.0.is_null() { return None; }
    let thread_id = unsafe { GetWindowThreadProcessId(foreground, None) };
    let mut gui = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    if thread_id == 0 || unsafe { GetGUIThreadInfo(thread_id, &mut gui) }.is_err() || gui.hwndFocus.0.is_null() {
        return None;
    }
    let mut pid = 0;
    if unsafe { GetWindowThreadProcessId(gui.hwndFocus, Some(&mut pid)) } == 0 { return None; }
    Some(ReplayTarget { foreground: foreground.0 as isize, focus: gui.hwndFocus.0 as isize, pid })
}

fn replay_inputs(events: &[BufferedKey]) -> Vec<INPUT> {
    events
        .iter()
        .map(|event| {
            let mut flags = KEYEVENTF_SCANCODE;
            if event.extended {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            if !event.down {
                flags |= KEYEVENTF_KEYUP;
            }
            key_input(event.scan, flags, KEYBOARD_REPLAY_TAG)
        })
        .collect()
}

fn watchdog_thread() {
    let mut watchdog = Watchdog::new(0);
    let mut last_probe_count = PROBE_COUNT.load(Ordering::Acquire);
    let mut last_callback_count = CALLBACK_COUNT.load(Ordering::Relaxed);
    let started = Instant::now();
    while !SHUTDOWN.load(Ordering::Acquire) {
        thread::sleep(PROBE_INTERVAL);
        if SHUTDOWN.load(Ordering::Acquire) {
            break;
        }
        // Re-read the owner's state even if a worker notification was lost.
        let thread_id = HOOK_THREAD_ID.load(Ordering::Acquire);
        if thread_id != 0 {
            let _ = unsafe { PostThreadMessageW(thread_id, WM_RECONCILE_INPUT_BARRIER, WPARAM(0), LPARAM(0)) };
        }
        let installed = HOOK_INSTALLED.load(Ordering::Acquire);
        let callbacks = CALLBACK_COUNT.load(Ordering::Relaxed);
        let callback_delta = callbacks.wrapping_sub(last_callback_count);
        // Events arriving during SendInput belong to the next interval.
        last_callback_count = callbacks;
        let interval = watchdog_interval(installed, callback_delta);
        let mut sent = 0;
        let mut error = 0;
        let mut send_ms = 0;
        if interval == WatchdogInterval::Probe {
            let mut probe_down = virtual_key_input(PROBE_VK, Default::default());
            let mut probe_up = virtual_key_input(
                PROBE_VK,
                windows::Win32::UI::Input::KeyboardAndMouse::KEYEVENTF_KEYUP,
            );
            probe_down.Anonymous.ki.dwExtraInfo = WATCHDOG_TAG;
            probe_up.Anonymous.ki.dwExtraInfo = WATCHDOG_TAG;
            let send_started = Instant::now();
            sent = unsafe {
                SetLastError(WIN32_ERROR(0));
                let sent = SendInput(&[probe_down, probe_up], std::mem::size_of::<INPUT>() as i32);
                if sent != 2 { error = GetLastError().0; }
                sent
            };
            send_ms = send_started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        }
        let count = PROBE_COUNT.load(Ordering::Acquire);
        let arrived = count.wrapping_sub(last_probe_count);
        last_probe_count = count;
        let sample = HookProbeDiagnostics {
            at_ms: crate::now_ms(),
            installed,
            sent,
            error,
            send_ms,
            arrived,
            callbacks: callback_delta,
            callbacks_total: callbacks,
        };
        let now = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let (repair_keyboard, repair_mouse) = capture_repairs(
            watchdog.tick(now, interval.is_live(arrived != 0)),
            MOUSE_HOOK_INSTALLED.load(Ordering::Acquire),
            QUIET_REQUESTED.load(Ordering::Acquire),
        );
        if repair_keyboard {
            // Publish only at the existing reinstall boundary. The sample describes the
            // latest interval, not necessarily the synchronous result of this SendInput.
            *LAST_FAILED_PROBE.lock().unwrap_or_else(|e| e.into_inner()) = Some(sample);
            let thread_id = HOOK_THREAD_ID.load(Ordering::Acquire);
            if thread_id != 0 {
                let _ = unsafe {
                    PostThreadMessageW(thread_id, WM_REINSTALL_HOOK, WPARAM(0), LPARAM(0))
                };
            }
        }
        if repair_mouse {
            let thread_id=HOOK_THREAD_ID.load(Ordering::Acquire);
            if thread_id!=0{let _=unsafe{PostThreadMessageW(thread_id,WM_RECONCILE_MOUSE,WPARAM(0),LPARAM(0))};}
        }
    }
}

fn key_input(
    unit: u16,
    flags: windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS,
    tag: usize,
) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: unit,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: tag,
            },
        },
    }
}

fn virtual_key_input(
    vk: u16,
    flags: windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS,
) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn scan_input(scan: Scan, release: bool) -> INPUT {
    let mut flags = KEYEVENTF_SCANCODE;
    if scan & 0xE000 != 0 {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if release {
        flags |= KEYEVENTF_KEYUP;
    }
    key_input(scan & 0x00FF, flags, INPUT_TAG)
}

fn push_modifiers(scans: &mut Vec<Scan>, mods: Mods) {
    if mods.ctrl {
        scans.push(0x1D);
    }
    if mods.shift {
        scans.push(0x2A);
    }
    if mods.alt {
        scans.push(0x38);
    }
    if mods.win {
        scans.push(0xE05B);
    }
}

fn send_inputs(inputs: &[INPUT]) -> Result<(), InputError> {
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize == inputs.len() {
        Ok(())
    } else {
        Err(InputError::InputRejected)
    }
}

fn send_text_inputs(inputs: &[INPUT]) -> Result<(), InputError> {
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) } as usize;
    if sent == inputs.len() {
        Ok(())
    } else if sent == 0 {
        Err(InputError::InputRejected)
    } else {
        Err(InputError::InputPartiallyRejected {
            sent,
            expected: inputs.len(),
        })
    }
}

struct TargetRequest {
    expected: Target,
    compatibility: bool,
    rewrite_epoch: Option<u64>,
    reply: mpsc::SyncSender<Result<(TargetIdentity, String), String>>,
}

fn verify_target(target: &Target, compatibility: bool) -> Result<(), InputError> {
    verify_target_in_mode(target, compatibility, None)
}

fn verify_target_in_mode(target: &Target, compatibility: bool, rewrite_epoch: Option<u64>) -> Result<(), InputError> {
    if target.element_id.is_empty() && !compatibility {
        return Err(InputError::TargetChangedWithDetails(format!(
            "target has no UI Automation element identity; expected target={}; observed snapshot=not sampled because the expected RuntimeId is empty",
            expected_target(target)
        )));
    }
    let reader = TARGET_READER
        .get_or_init(start_target_reader)
        .as_ref()
        .map_err(|reason| {
            InputError::TargetCheckUnavailable(format!(
                "{reason}; expected target={}; observed snapshot=reader unavailable",
                expected_target(target)
            ))
        })?;
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    reader
        .send(TargetRequest {
            expected: target.clone(),
            compatibility,
            rewrite_epoch,
            reply: reply_tx,
        })
        .map_err(|error| {
            InputError::TargetCheckUnavailable(format!(
                "{error}; expected target={}; observed snapshot=request could not be sent",
                expected_target(target)
            ))
        })?;
    let current = reply_rx
        .recv_timeout(TARGET_CHECK_TIMEOUT)
        .map_err(|_| {
            InputError::TargetCheckTimedOutWithDetails(format!(
                "target check timed out; expected target={}; observed snapshot=unavailable (reader did not reply within {} ms)",
                expected_target(target), TARGET_CHECK_TIMEOUT.as_millis()
            ))
        })?
        .map_err(InputError::TargetCheckUnavailable)?;
    let (current, details) = current;
    let matched =
        if compatibility && (target.element_id.is_empty() || current.element_id.is_empty()) {
            target.identity().matches_window_process(&current)
        } else {
            target
                .identity()
                .matches_in_window_tree(&current, current.element_window)
        };
    if matched {
        Ok(())
    } else {
        Err(InputError::TargetChangedWithDetails(format!(
            "foreground window, focused window, process, or UIA element changed; expected target={}; observed snapshot={}",
            expected_target(target),
            details
        )))
    }
}

fn verify_window_process(target: &Target) -> Result<(), InputError> {
    if !super::is_one_to_one_native_edit_class(&window_class(HWND(target.focus as *mut _))) {
        return Err(InputError::TargetChangedWithDetails(
            "cannot safely return Tab after UI Automation timed out because the target is not a one-to-one native Edit/RichEdit control".into(),
        ));
    }
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.0.is_null() {
        return Err(InputError::TargetChangedWithDetails(
            "foreground window is unavailable while returning a captured key".into(),
        ));
    }
    let thread_id = unsafe { GetWindowThreadProcessId(foreground, None) };
    let mut gui = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    if thread_id == 0 || unsafe { GetGUIThreadInfo(thread_id, &mut gui) }.is_err() {
        return Err(InputError::TargetChangedWithDetails(
            "focused window is unavailable while returning a captured key".into(),
        ));
    }
    let focus = gui.hwndFocus;
    let mut pid = 0;
    if focus.0.is_null() || unsafe { GetWindowThreadProcessId(focus, Some(&mut pid)) } == 0 {
        return Err(InputError::TargetChangedWithDetails(
            "focused process is unavailable while returning a captured key".into(),
        ));
    }
    if foreground.0 as isize != target.foreground
        || focus.0 as isize != target.focus
        || pid != target.pid
    {
        return Err(InputError::TargetChangedWithDetails(format!(
            "foreground window, focused window, or process changed before returning key; expected foreground=0x{:X}, focus=0x{:X}, pid={}; observed foreground=0x{:X}, focus=0x{:X}, pid={pid}",
            target.foreground,
            target.focus,
            target.pid,
            foreground.0 as isize,
            focus.0 as isize,
        )));
    }
    Ok(())
}

fn window_class(hwnd: HWND) -> String {
    let mut name = [0u16; 128];
    let length = unsafe { GetClassNameW(hwnd, &mut name) };
    if length <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&name[..length as usize])
    }
}

fn start_target_reader() -> Result<mpsc::Sender<TargetRequest>, String> {
    let (sender, receiver) = mpsc::channel::<TargetRequest>();
    thread::Builder::new()
        .name("writepilot-target-identity".into())
        .spawn(move || {
            let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if initialized.is_err() {
                while let Ok(request) = receiver.recv() {
                    let _ = request.reply.send(Err(format!(
                        "COM MTA initialization failed: HRESULT 0x{:08X}; expected target={}; observed snapshot=COM apartment unavailable",
                        initialized.0 as u32, expected_target(&request.expected)
                    )));
                }
                return;
            }
            while let Ok(request) = receiver.recv() {
                let _ = request.reply.send(read_target_identity(&request.expected, request.compatibility, request.rewrite_epoch));
            }
            unsafe { CoUninitialize() };
        })
        .map_err(|error| format!("could not start target identity reader: {error}"))?;
    Ok(sender)
}

fn expected_target(target: &Target) -> String {
    format!(
        "foreground=0x{:X}, focus=0x{:X}, pid={}, RuntimeId={:?}",
        target.foreground, target.focus, target.pid, target.element_id
    )
}

fn process_name(pid: u32) -> Option<String> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()? };
    let mut path = [0u16; 32768];
    let mut length = path.len() as u32;
    let result = unsafe {
        QueryFullProcessImageNameW(
            process,
            windows::Win32::System::Threading::PROCESS_NAME_FORMAT(0),
            windows::core::PWSTR(path.as_mut_ptr()),
            &mut length,
        )
    }
    .is_ok();
    unsafe {
        let _ = windows::Win32::Foundation::CloseHandle(process);
    }
    if !result {
        return None;
    }
    std::path::Path::new(&String::from_utf16_lossy(&path[..length as usize]))
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

fn read_target_identity(
    expected: &Target,
    compatibility: bool,
    rewrite_epoch: Option<u64>,
) -> Result<(TargetIdentity, String), String> {
    let thread = format!("{:?}", thread::current().id());
    let mut observed = format!(
        "foreground=unavailable, focus=unavailable, focus_pid=unavailable, UIA={{CurrentProcessId=unavailable, CurrentNativeWindowHandle=unavailable, class=unavailable, control_type=unavailable, FrameworkId=unavailable, RuntimeId=unavailable}}, obtained_on_thread={thread}, COM=MTA"
    );
    let fail = |reason: &str, observed: &str| {
        format!(
            "{reason}; expected target={}; observed snapshot={observed}",
            expected_target(expected)
        )
    };
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.0.is_null() {
        return Err(fail("no foreground window", &observed));
    }
    observed = observed.replacen(
        "foreground=unavailable",
        &format!("foreground=0x{:X}", foreground.0 as isize),
        1,
    );
    let thread_id = unsafe { GetWindowThreadProcessId(foreground, None) };
    if thread_id == 0 {
        return Err(fail("foreground window has no GUI thread", &observed));
    }
    let mut gui = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    if let Err(error) = unsafe { GetGUIThreadInfo(thread_id, &mut gui) } {
        return Err(fail(
            &format!("GetGUIThreadInfo failed: {error}"),
            &observed,
        ));
    }
    let focus = gui.hwndFocus;
    observed = observed.replacen(
        "focus=unavailable",
        &format!("focus=0x{:X}", focus.0 as isize),
        1,
    );
    if focus.0.is_null() {
        return Err(fail(
            "foreground GUI thread has no focused window",
            &observed,
        ));
    }
    let mut pid = 0;
    if unsafe { GetWindowThreadProcessId(focus, Some(&mut pid)) } == 0 || pid == 0 {
        return Err(fail("focused window has no process id", &observed));
    }
    observed = observed.replacen("focus_pid=unavailable", &format!("focus_pid={pid}"), 1);
    if compatibility && expected.element_id.is_empty() {
        return Ok((
            TargetIdentity {
                foreground: foreground.0 as isize,
                focus: focus.0 as isize,
                pid,
                element_id: Vec::new(),
                element_window: ElementWindowRelation::Unspecified,
            },
            observed,
        ));
    }
    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) }
            .map_err(|error| fail(&format!("UI Automation unavailable: {error}"), &observed))?;
    let element = unsafe { automation.GetFocusedElement() }.map_err(|error| {
        fail(
            &format!("focused UIA element unavailable: {error}"),
            &observed,
        )
    })?;
    let element_pid = unsafe { element.CurrentProcessId() }.map_err(|error| {
        fail(
            &format!("UIA CurrentProcessId unavailable: {error}"),
            &observed,
        )
    })?;
    let element_hwnd = unsafe { element.CurrentNativeWindowHandle() }.map_err(|error| {
        fail(
            &format!("UIA CurrentNativeWindowHandle unavailable: {error}"),
            &observed,
        )
    })?;
    let class = unsafe { element.CurrentClassName() }
        .map(|v| v.to_string())
        .unwrap_or_else(|e| format!("unavailable: {e}"));
    let control_type = unsafe { element.CurrentControlType() }
        .map(|v| v.0)
        .map(|v| v.to_string())
        .unwrap_or_else(|e| format!("unavailable: {e}"));
    let framework = unsafe { element.CurrentFrameworkId() }
        .map(|v| v.to_string())
        .unwrap_or_else(|e| format!("unavailable: {e}"));
    observed = format!(
        "foreground=0x{:X}, focus=0x{:X}, focus_pid={pid}, UIA={{CurrentProcessId={element_pid}, CurrentNativeWindowHandle=0x{:X}, class={class:?}, control_type={control_type}, FrameworkId={framework:?}, RuntimeId=unavailable}}, obtained_on_thread={thread}, COM=MTA",
        foreground.0 as isize, focus.0 as isize, element_hwnd.0 as isize
    );
    let runtime_id = unsafe { element.GetRuntimeId() }
        .map_err(|error| fail(&format!("UIA RuntimeId unavailable: {error}"), &observed))?;
    let element_id = unsafe { copy_runtime_id(runtime_id) }
        .map_err(|error| fail(&format!("UIA RuntimeId unreadable: {error}"), &observed))?;
    observed = format!(
        "foreground=0x{:X}, focus=0x{:X}, focus_pid={pid}, UIA={{CurrentProcessId={element_pid}, CurrentNativeWindowHandle=0x{:X}, class={class:?}, control_type={control_type}, FrameworkId={framework:?}, RuntimeId={element_id:?}}}, obtained_on_thread={thread}, COM=MTA",
        foreground.0 as isize, focus.0 as isize, element_hwnd.0 as isize
    );
    if !super::element_process_matches(expected.pid, pid, element_pid) {
        return Err(fail(
            "focused UIA element belongs to a different process",
            &observed,
        ));
    }
    let element_window = element_window_relation(element_hwnd.0 as isize, focus.0 as isize);
    if element_window == ElementWindowRelation::Different {
        return Err(fail(
            "focused UIA element belongs to a different HWND",
            &observed,
        ));
    }
    if let Some(epoch) = rewrite_epoch {
        // A retained UIA object can still report A's valid RuntimeId after focus
        // has already moved to B inside the same native window. Reacquire focus
        // after all property reads and compare the actual automation elements.
        let same_element = unsafe { automation.GetFocusedElement()
            .and_then(|current| automation.CompareElements(&element, &current)) }
            .is_ok_and(|same| same.as_bool());
        let sampled = ReplayTarget { foreground: foreground.0 as isize, focus: focus.0 as isize, pid };
        if !crate::logic::rewrite_focus_unchanged(same_element, sampled, replay_target(), epoch,
            REWRITE_FOCUS_EPOCH.load(Ordering::Acquire)) {
            return Err(fail("Rewrite source changed while verifying the focused UIA element", &observed));
        }
    }
    Ok((
        TargetIdentity {
            foreground: foreground.0 as isize,
            focus: focus.0 as isize,
            pid,
            element_id,
            element_window,
        },
        observed,
    ))
}

/// Classify the UIA element's native HWND against the current GUI focus HWND.
/// Chromium often reports no HWND or a related HWND within the same top-level window.
pub fn element_window_relation(element: isize, focus: isize) -> ElementWindowRelation {
    use windows::Win32::Foundation::HWND;
    if element == 0 {
        return ElementWindowRelation::Unspecified;
    }
    if element == focus {
        return ElementWindowRelation::Same;
    }
    let element = HWND(element as *mut _);
    let focus = HWND(focus as *mut _);
    let element_root = unsafe { GetAncestor(element, GA_ROOT) };
    let focus_root = unsafe { GetAncestor(focus, GA_ROOT) };
    if element_root.0.is_null() || element_root != focus_root {
        return ElementWindowRelation::Different;
    }
    if unsafe { IsChild(element, focus) }.as_bool() || unsafe { IsChild(focus, element) }.as_bool()
    {
        ElementWindowRelation::AncestorOrDescendant
    } else {
        ElementWindowRelation::Different
    }
}

unsafe fn copy_runtime_id(
    array: *mut windows::Win32::System::Com::SAFEARRAY,
) -> Result<Vec<i32>, String> {
    if array.is_null() {
        return Err("UIA element has no runtime ID".into());
    }
    let bounds = unsafe { SafeArrayGetLBound(array, 1) }
        .and_then(|low| unsafe { SafeArrayGetUBound(array, 1) }.map(|high| (low, high)));
    let (low, high) = match bounds {
        Ok(bounds) if bounds.1 >= bounds.0 && bounds.1 - bounds.0 <= 64 => bounds,
        _ => {
            unsafe {
                let _ = SafeArrayDestroy(array);
            }
            return Err("UIA runtime ID has invalid bounds".into());
        }
    };
    let mut ids = Vec::with_capacity((high - low + 1) as usize);
    for index in low..=high {
        let mut value = 0i32;
        if let Err(error) =
            unsafe { SafeArrayGetElement(array, &index, (&mut value as *mut i32).cast()) }
        {
            unsafe {
                let _ = SafeArrayDestroy(array);
            }
            return Err(error.to_string());
        }
        ids.push(value);
    }
    unsafe {
        let _ = SafeArrayDestroy(array);
    }
    Ok(ids)
}
