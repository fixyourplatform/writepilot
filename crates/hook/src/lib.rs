mod logic;

use std::{
    fmt,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

static CLOCK_EPOCH: OnceLock<Instant> = OnceLock::new();

/// Milliseconds since this process first used the hook clock.
pub fn now_ms() -> u64 {
    CLOCK_EPOCH
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

pub use logic::{ElementWindowRelation, TargetIdentity, element_process_matches};

/// Identifies this product's verified input, including its native-preview guardian.
pub const OWN_INPUT_TAG: usize = 0x5750_494E_5055_5401;
/// Native guardian packets must not change the hook's physical modifier state.
pub const NATIVE_PREVIEW_INPUT_TAG: usize = 0x5750_5052_4556_494e;

#[cfg(any(windows,test))]
pub(crate) fn barrier_packet_replayable(age_ms:u64,reservation_owned:bool)->bool {reservation_owned || age_ms<=500}

#[cfg(test)]
mod reservation_replay_tests {
    #[test]
    fn verified_reservation_cleanup_keeps_input_after_the_ordinary_replay_ttl() {
        // These are the four packets of Shift down, x down/up, Shift up after
        // a slow renderer clearance. Every member must survive as one pair.
        let ages=[654,653,653,652];
        assert!(ages.into_iter().all(|age|super::barrier_packet_replayable(age,true)));
        assert!(!super::barrier_packet_replayable(654,false));
        assert!(super::barrier_packet_replayable(500,false));
    }
}

/// Aggregate watchdog observations only: no key identity, field identity or text.
/// `sent` counts events accepted by SendInput. `arrived` counts probe callbacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookProbeDiagnostics {
    pub at_ms: u64,
    pub installed: bool,
    pub sent: u32,
    pub error: u32,
    /// Zero when the interval did not attempt a probe.
    pub send_ms: u64,
    pub arrived: u64,
    /// Non-probe callbacks before the probe decision. Any nonzero count
    /// establishes liveness and skips SendInput for this interval.
    pub callbacks: u64,
    /// Cumulative non-probe callbacks at the same sample boundary.
    pub callbacks_total: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookState {
    Installed,
    Reinstalled { reason: String, duration_ms: u64, probe: Option<HookProbeDiagnostics> },
    /// The hook is not installed or the condition persists until reinstallation.
    /// One-off delivery failures are reported through [`HookEvent::Notice`].
    Unavailable { reason: String },
    Stopped,
}

/// One input batch the hook did not deliver. The hook stays installed: this is never a state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookNotice {
    AcceptKeyExpired,
    DelayedReplayRejected,
    BarrierOverflow,
    RecoveryClickFailed,
    SiblingActionsSuppressed,
    BarrierFieldChanged,
    BarrierReplayRejected,
    BarrierBatchIncomplete,
    BarrierInputStale,
    DelayedKeyTargetChanged,
    BarrierKeyTargetChanged,
}

impl HookNotice {
    pub const ALL: [HookNotice; 11] = [
        Self::AcceptKeyExpired,
        Self::DelayedReplayRejected,
        Self::BarrierOverflow,
        Self::RecoveryClickFailed,
        Self::SiblingActionsSuppressed,
        Self::BarrierFieldChanged,
        Self::BarrierReplayRejected,
        Self::BarrierBatchIncomplete,
        Self::BarrierInputStale,
        Self::DelayedKeyTargetChanged,
        Self::BarrierKeyTargetChanged,
    ];

    /// Closed, text-free code for the log and technical reports.
    pub const fn code(self) -> &'static str {
        match self {
            Self::AcceptKeyExpired => "accept_key_expired",
            Self::DelayedReplayRejected => "delayed_replay_rejected",
            Self::BarrierOverflow => "barrier_overflow",
            Self::RecoveryClickFailed => "recovery_click_failed",
            Self::SiblingActionsSuppressed => "sibling_actions_suppressed",
            Self::BarrierFieldChanged => "barrier_field_changed",
            Self::BarrierReplayRejected => "barrier_replay_rejected",
            Self::BarrierBatchIncomplete => "barrier_batch_incomplete",
            Self::BarrierInputStale => "barrier_input_stale",
            Self::DelayedKeyTargetChanged => "delayed_key_target_changed",
            Self::BarrierKeyTargetChanged => "barrier_key_target_changed",
        }
    }
}

/// Whether removal of the native draft has been confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarrierState {
    CleanupUnconfirmed,
    Clear,
}

impl BarrierState {
    pub const ALL: [Self; 2] = [Self::CleanupUnconfirmed, Self::Clear];

    pub const fn code(self) -> &'static str {
        match self {
            Self::CleanupUnconfirmed => "cleanup_unconfirmed",
            Self::Clear => "clear",
        }
    }
}

#[cfg(test)]
#[test]
fn barrier_state_codes_are_distinct_and_closed() {
    use BarrierState::{CleanupUnconfirmed, Clear};
    assert_eq!(BarrierState::ALL, [CleanupUnconfirmed, Clear]);
    assert_eq!(BarrierState::ALL.map(BarrierState::code), ["cleanup_unconfirmed", "clear"]);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookEvent {
    /// The source belongs to the snapshot used at the physical shortcut, never to its later delivery.
    RewriteCheck { source: Option<Target>, lease: AcceptLease },
    /// Carries the exact ownership acquired on the hook thread, including replayed Tabs.
    AcceptCommand {
        snapshot: u64,
        command: writepilot_core::keys::Command,
        lease: AcceptLease,
    },
    /// Result of checking the FIFO head while the previous acceptance still owns it.
    AcceptContinuation {
        previous: AcceptLease,
        next: Option<(AcceptLease, writepilot_core::keys::Command)>,
    },
    Command {
        snapshot: u64,
        command: writepilot_core::keys::Command,
    },
    /// A passed key may change field text or selection. No key identity or text is retained.
    KeyPassed {
        at_ms: u64,
    },
    /// Known OS focus navigation, with no possible text edit implied by this key.
    FocusNavigation { at_ms: u64 },
    /// A wheel message observed by the hook. No pointer position or scroll delta is retained.
    Scroll { at_ms: u64 },
    State(HookState),
    Barrier(BarrierState),
    /// A one-off input delivery failure while the hook remains installed.
    Notice(HookNotice),
    /// The Rewrite key went to the application, and why (a closed code, no text).
    RewriteKeyPassed(writepilot_core::keys::RewritePass),
}

#[cfg(test)]
#[test]
fn wheel_messages_produce_only_a_scroll_timestamp() {
    assert_eq!(scroll_event(0x020a, 0, || 42), Some(HookEvent::Scroll { at_ms: 42 }));
    assert_eq!(scroll_event(0x020e, 0, || 43), Some(HookEvent::Scroll { at_ms: 43 }));
    assert_eq!(scroll_event(0x0201, 0, || 44), None);
    assert_eq!(scroll_event(0x020a, OWN_INPUT_TAG, || 45), None);
    assert_eq!(scroll_event(0x020e, NATIVE_PREVIEW_INPUT_TAG, || 46), None);
}

#[cfg(any(windows, test))]
fn scroll_event(message: u32, extra_info: usize, timestamp: impl FnOnce() -> u64) -> Option<HookEvent> {
    // Win32 message IDs, also used by the platform-independent hook tests.
    const WM_MOUSEWHEEL: u32 = 0x020a;
    const WM_MOUSEHWHEEL: u32 = 0x020e;
    (matches!(message, WM_MOUSEWHEEL | WM_MOUSEHWHEEL)
        && !matches!(extra_info, OWN_INPUT_TAG | NATIVE_PREVIEW_INPUT_TAG))
        .then(|| HookEvent::Scroll { at_ms: timestamp() })
}

#[cfg(any(windows, test))]
fn mouse_barrier_flags(message: u32) -> Option<u32> {
    // Win32 mouse message IDs and their corresponding SendInput flags.
    match message {
        0x0201 => Some(0x0002), // WM_LBUTTONDOWN -> MOUSEEVENTF_LEFTDOWN
        0x0202 => Some(0x0004), // WM_LBUTTONUP -> MOUSEEVENTF_LEFTUP
        0x0204 => Some(0x0008), // WM_RBUTTONDOWN -> MOUSEEVENTF_RIGHTDOWN
        0x0205 => Some(0x0010), // WM_RBUTTONUP -> MOUSEEVENTF_RIGHTUP
        0x0207 => Some(0x0020), // WM_MBUTTONDOWN -> MOUSEEVENTF_MIDDLEDOWN
        0x0208 => Some(0x0040), // WM_MBUTTONUP -> MOUSEEVENTF_MIDDLEUP
        0x020a => Some(0x0800), // WM_MOUSEWHEEL -> MOUSEEVENTF_WHEEL
        0x020b => Some(0x0080), // WM_XBUTTONDOWN -> MOUSEEVENTF_XDOWN
        0x020c => Some(0x0100), // WM_XBUTTONUP -> MOUSEEVENTF_XUP
        0x020e => Some(0x1000), // WM_MOUSEHWHEEL -> MOUSEEVENTF_HWHEEL
        _ => None,
    }
}

#[cfg(test)]
#[test]
fn wheel_messages_have_barrier_replay_flags() {
    assert_eq!(mouse_barrier_flags(0x020a), Some(0x0800));
    assert_eq!(mouse_barrier_flags(0x020e), Some(0x1000));
    assert_eq!(mouse_barrier_flags(0x0200), None);
}

#[cfg(any(windows, test))]
fn mouse_barrier_data(mouse_data: u32) -> u32 {
    // Wheel deltas are signed 16-bit values. XBUTTON1/2 are positive.
    (mouse_data >> 16) as u16 as i16 as i32 as u32
}

#[cfg(test)]
#[test]
fn mouse_barrier_replay_preserves_signed_wheel_deltas_and_xbutton() {
    assert_eq!(mouse_barrier_data(0xff88_0000), 0xffff_ff88);
    assert_eq!(mouse_barrier_data(0x0078_0000), 120);
    assert_eq!(mouse_barrier_data(0x0002_0000), 2);
    assert_eq!(mouse_barrier_data(0x8000_ffff), 0xffff_8000);
    assert_eq!(mouse_barrier_data(0x7fff_ffff), 32_767);
}

/// Build the text-free runtime observation for a physical key passed to Windows.
pub fn passed_key_event(event: writepilot_core::keys::KeyEvent, at_ms: u64) -> Option<HookEvent> {
    use writepilot_core::keys::{is_modifier, SCAN_TAB};
    if !event.down || event.own || is_modifier(event.scan) { return None; }
    // Print Screen (0xE037), Alt+Print Screen (SysRq, 0x54) and any key held with Win never type into the field;
    // Win+Shift+S and Print Screen open the screen snip, whose focus change must still let the hint be parked.
    let no_text = event.mods.win || event.scan == 0xE037 || event.scan == 0x54;
    if no_text || (event.scan == SCAN_TAB && event.mods.alt && !event.mods.ctrl) {
        Some(HookEvent::FocusNavigation { at_ms })
    } else { Some(HookEvent::KeyPassed { at_ms }) }
}

/// Observe a key that will pass; the runtime event retains no key identity.
pub fn observe_passed_key(checks: Option<&PresentationChecks>, event: writepilot_core::keys::KeyEvent,
    target: Option<(isize, isize, u32)>, at_ms: u64) -> Option<HookEvent> {
    let observation = passed_key_event(event, at_ms);
    if matches!(observation, Some(HookEvent::KeyPassed { .. })) { request_panel_clear_for_target(checks, target); }
    observation
}

fn request_panel_clear_for_target(checks: Option<&PresentationChecks>, target: Option<(isize, isize, u32)>) {
    let Some(checks) = checks else { return; };
    let Some((foreground, focus, pid)) = target else { return; };
    if checks.target.as_ref().is_none_or(|t| (t.foreground, t.focus, t.pid) != (foreground, focus, pid)) { return; }
    if let Some(check) = checks.offered.as_ref().filter(|check| check.visible())
        && let Some(request) = &check.panel_clearer {
        let _ = request(check.generation); // Failure leaves ordinary input and runtime cleanup unchanged.
    }
}

/// Counts cleanup state transitions. Odd means cleanup is unconfirmed.
#[derive(Default)]
pub struct CleanupTransitions(AtomicU64);

impl CleanupTransitions {
    pub const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    /// Returns whether the cleanup state changed.
    pub fn set_unconfirmed(&self, unconfirmed: bool) -> bool {
        self.0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                (current & 1 != u64::from(unconfirmed)).then(|| current.wrapping_add(1))
            })
            .is_ok()
    }

    pub fn get(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }
}

/// A native temporary draft must be removed before an unrelated physical input is
/// delivered. All methods are nonblocking; native work runs on the draft worker.
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
pub trait InputBarrier: Send + Sync {
    fn active(&self) -> bool;
    fn clearing(&self) -> bool;
    fn blocks(&self, foreground: isize, focus: isize, pid: u32) -> bool;
    fn request_clear(&self);
    /// Every change increments the counter. Odd means cleanup is unconfirmed.
    fn cleanup_transitions(&self) -> u64 { 0 }
    fn hold_modifiers(&self)->bool {false}
    /// Queue ordinary input while retaining an owned blank tail. The hook owns
    /// raw packets; the worker grants one changing packet per fresh UIA snapshot.
    fn retain_input(&self)->bool {false}
    fn retained_permit(&self,_changing:bool)->bool {false}
    fn retained_delivered(&self,_changing:bool) {}
    fn retained_idle(&self) {}
    fn request_recovery_click(&self,_sequence:u64,_x:i32,_y:i32) {}
    fn take_recovery_click(&self,_sequence:u64,_x:i32,_y:i32)->bool {false}
    fn take_focus_invalidation(&self)->bool {false}
    fn request_popup_dismiss(&self,_window:isize,_pid:u32) {}
}

/// Bounded control-flow observations, never arbitrary scan codes or field text.
#[derive(Debug, Clone, Default)]
pub struct NativePreviewGateDiagnostics {
    pub quiet_preserved: u64, pub command_clears: u64, pub passed_clears: u64,
    pub all_held: u64, pub all_gate_pass: u64, pub all_gate_accept: u64,
    pub snapshot_dropped: u64,
    /// at_ms, snapshot, receipt generation, valid_until, lineage, consumed, end,
    /// offered start, flags. Last accept-all down only; fixed size, never a log.
    pub all_state: [u64; 9],
}

/// An exact presentation's nonblocking atomic visibility check. The producer must
/// supply only an atomic read here: no UIA, drawing, locks, callbacks or waits.
#[derive(Clone)]
pub struct PresentationCheck {
    generation: u64,
    shown: std::sync::Arc<dyn Fn() -> Option<usize> + Send + Sync>,
    panel_clearer: Option<std::sync::Arc<dyn Fn(u64) -> bool + Send + Sync>>,
}
impl PresentationCheck {
    /// All or nothing: the whole presentation is visible or none of it.
    pub fn new(generation: u64, visible: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self::bounded(generation, move || visible().then_some(usize::MAX))
    }
    /// A suggestion that may be confirmed on screen only up to an offset of the offer (`Offered` coordinates) while a
    /// longer frame of it is drawn: `Some(usize::MAX)` all of it, `Some(end)` up to `end`, `None` nothing.
    pub fn bounded(generation: u64, shown: impl Fn() -> Option<usize> + Send + Sync + 'static) -> Self {
        Self { generation, shown: std::sync::Arc::new(shown), panel_clearer: None }
    }
    /// Optional best-effort producer: atomic checks and a nonblocking message only.
    /// It must never wait for renderer work, invoke UIA or acquire a mutex.
    pub fn with_panel_clearer(mut self, request: impl Fn(u64) -> bool + Send + Sync + 'static) -> Self {
        self.panel_clearer = Some(std::sync::Arc::new(request)); self
    }
    fn shown(&self) -> Option<usize> { (self.shown)() }
    fn visible(&self) -> bool { self.shown().is_some() }
}
impl std::fmt::Debug for PresentationCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PresentationCheck").field("generation", &self.generation).finish_non_exhaustive()
    }
}
impl PartialEq for PresentationCheck {
    fn eq(&self, other: &Self) -> bool { self.generation == other.generation }
}
impl Eq for PresentationCheck {}

/// Candidate offers stay inert until their own receipt becomes Visible. Missing
/// checks deny presentation-dependent input; legacy unguarded snapshots remain separate.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PresentationChecks {
    pub target: Option<Target>,
    pub offered: Option<PresentationCheck>,
    pub swap: Option<PresentationCheck>,
    pub pick: Option<PresentationCheck>,
}
impl PresentationChecks {
    pub fn visibility_for(&self, foreground: isize, focus: isize, pid: u32) -> writepilot_core::keys::PresentationVisibility {
        if self.target.as_ref().is_none_or(|t| t.foreground != foreground || t.focus != focus || t.pid != pid) {
            return writepilot_core::keys::PresentationVisibility::NONE;
        }
        self.visibility()
    }
    pub fn visibility(&self) -> writepilot_core::keys::PresentationVisibility {
        // One read, so the flag and its end come from the same moment.
        let offered = self.offered.as_ref().and_then(PresentationCheck::shown);
        writepilot_core::keys::PresentationVisibility {
            offered: offered.is_some(),
            offered_end: offered.unwrap_or(usize::MAX),
            swap: self.swap.as_ref().is_some_and(PresentationCheck::visible),
            pick: self.pick.as_ref().is_some_and(PresentationCheck::visible),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AcceptLease {
    pub generation: u64,
    pub acceptance: u64,
    pub deadline_ms: u64,
}

/// Cancellation and the input commit share one atomic state. A field reading may
/// veto input only while it can still win against the hook's mutation claim.
#[derive(Clone, Default)]
pub struct AcceptCancellation(std::sync::Arc<std::sync::atomic::AtomicU8>,
    std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<dyn Fn() + Send + Sync>>>>);
impl std::fmt::Debug for AcceptCancellation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcceptCancellation").field("cancelled", &self.cancelled()).finish()
    }
}
impl AcceptCancellation {
    const CANCELLED: u8 = 1;
    const MUTATION: u8 = 2;

    pub fn cancel(&self) {
        self.0.fetch_or(Self::CANCELLED, std::sync::atomic::Ordering::AcqRel);
        if let Some(revoke) = self.1.lock().unwrap_or_else(|e| e.into_inner()).as_ref() { revoke(); }
    }
    /// Link an atomic-only shared native permit. Registration and cancellation are
    /// serialized so an already-cancelled request can never acquire a live permit.
    pub fn link_native_revocation(&self, revoke: impl Fn() + Send + Sync + 'static) {
        let mut observer = self.1.lock().unwrap_or_else(|e| e.into_inner());
        *observer = Some(std::sync::Arc::new(revoke));
        if self.cancelled() { if let Some(revoke) = observer.as_ref() { revoke(); } }
    }
    pub fn cancelled(&self) -> bool { self.0.load(std::sync::atomic::Ordering::Acquire) & Self::CANCELLED != 0 }
    pub fn mutation_started(&self) -> bool { self.0.load(std::sync::atomic::Ordering::Acquire) & Self::MUTATION != 0 }

    /// Atomically veto an edit that has not begun. False means the reading may
    /// already describe our own input; do not abandon that edit's accounting.
    pub fn cancel_before_mutation(&self) -> bool {
        let cancelled = self.0.compare_exchange(0, Self::CANCELLED, std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire).is_ok();
        if cancelled { if let Some(revoke) = self.1.lock().unwrap_or_else(|e| e.into_inner()).as_ref() { revoke(); } }
        cancelled
    }

    /// The hook calls this immediately before SendInput, in the same turn as its
    /// lease/target/deadline checks. Exactly one of this and context cancellation wins.
    pub fn begin_mutation(&self) -> bool {
        self.0.compare_exchange(0, Self::MUTATION, std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire).is_ok()
    }

    /// Only a packet with zero accepted events can give up the mutation claim.
    pub fn no_input_sent(&self) {
        self.0.fetch_and(!Self::MUTATION, std::sync::atomic::Ordering::AcqRel);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MutationRisk { None, Possible, Confirmed }

#[cfg(test)]
mod native_revocation_tests {
    use super::AcceptCancellation;
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    #[test]
    fn shortcut_opening_and_return_have_exactly_one_winner() {
        for _ in 0..128 {
            let claim = AcceptCancellation::default();
            let opener = claim.clone();
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let start = barrier.clone();
            let runtime = std::thread::spawn(move || { start.wait(); opener.begin_mutation() });
            barrier.wait();
            let consumed = crate::logic::settle_shortcut_claim(&claim);
            assert_eq!(runtime.join().unwrap(), consumed, "opening wins exactly when native return loses");
        }
    }
    #[test]
    fn a_shortcut_claim_without_an_acknowledged_reply_does_not_consume_the_key() {
        for timeout_before_hook_reply in [false, true] {
            let claim = AcceptCancellation::default();
            if timeout_before_hook_reply { claim.cancel(); }
            // Publishing a claim to the hook never acknowledges an opening on the caller's behalf.
            assert!(!crate::logic::settle_shortcut_claim(&claim));
            assert!(!claim.begin_mutation(), "a late reply cannot open Rewrite after return");
        }
    }
    #[test]
    fn native_revocation_catches_cancel_before_registration_and_after_hook_claim() {
        for claimed in [false, true] {
            let cancellation = AcceptCancellation::default();
            if claimed { assert!(cancellation.begin_mutation()); }
            cancellation.cancel();
            let revoked = Arc::new(AtomicBool::new(false));
            let permit = revoked.clone();
            cancellation.link_native_revocation(move || { permit.store(true, Ordering::Release); });
            assert!(revoked.load(Ordering::Acquire));
            assert!(cancellation.cancelled());
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptOutcome {
    pub mutation: MutationRisk,
    pub result: Result<(), InputError>,
}
impl AcceptOutcome {
    pub fn refused(error: InputError) -> Self { Self { mutation: MutationRisk::None, result: Err(error) } }
    pub fn sent(result: Result<(), InputError>) -> Self {
        let mutation = match &result {
            Err(InputError::InputPartiallyRejected { sent: 0, .. }) => MutationRisk::None,
            _ => MutationRisk::Possible,
        };
        Self { mutation, result }
    }
}

#[derive(Debug, Clone)]
pub enum AcceptInput { Text(String), Paste }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub foreground: isize,
    pub focus: isize,
    pub pid: u32,
    /// UI Automation runtime ID copied by the field reader for this exact field.
    pub element_id: Vec<i32>,
}

impl Target {
    #[cfg(windows)]
    fn identity(&self) -> TargetIdentity {
        TargetIdentity {
            foreground: self.foreground,
            focus: self.focus,
            pid: self.pid,
            element_id: self.element_id.clone(),
            element_window: ElementWindowRelation::Same,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputError {
    HookUnavailable,
    TargetChanged(&'static str),
    ClipboardChanged,
    TargetCheckTimedOut,
    TargetChangedWithDetails(String),
    TargetCheckTimedOutWithDetails(String),
    TargetCheckUnavailable(String),
    InputRejected,
    InputPartiallyRejected { sent: usize, expected: usize },
    KeyboardReplayRejected,
    KeyboardBufferOverflow,
    KeyboardDelayExpired,
    UnsupportedPlatform,
}

#[cfg(any(windows, test))]
fn is_target_check_timeout(error: &InputError) -> bool {
    matches!(
        error,
        InputError::TargetCheckTimedOut | InputError::TargetCheckTimedOutWithDetails(_)
    )
}

#[cfg(any(windows, test))]
fn is_one_to_one_native_edit_class(class: &str) -> bool {
    let class = class.to_ascii_lowercase();
    class == "edit" || class.starts_with("richedit") || class.starts_with("richerichedit")
}

#[cfg(any(windows, test))]
fn needs_lightweight_tab_check(
    chord: &writepilot_core::keys::Chord,
    error: &InputError,
    native_class: &str,
) -> bool {
    chord.scan == writepilot_core::keys::SCAN_TAB
        && is_target_check_timeout(error)
        && is_one_to_one_native_edit_class(native_class)
}

impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HookUnavailable => f.write_str("keyboard hook is not running"),
            Self::ClipboardChanged => f.write_str("clipboard changed before acceptance commit"),
            Self::TargetChanged(reason) => write!(f, "target changed: {reason}"),
            Self::TargetCheckTimedOut => f.write_str("target identity check timed out"),
            Self::TargetChangedWithDetails(reason) => write!(f, "target changed: {reason}"),
            Self::TargetCheckTimedOutWithDetails(reason) => {
                write!(f, "target identity check timed out: {reason}")
            }
            Self::TargetCheckUnavailable(reason) => {
                write!(f, "target identity check failed: {reason}")
            }
            Self::InputRejected => f.write_str("Windows rejected the input packet"),
            Self::InputPartiallyRejected { sent, expected } => write!(
                f,
                "Windows accepted only {sent} of {expected} input events; text may be partially inserted"
            ),
            Self::KeyboardReplayRejected => {
                f.write_str("Windows rejected delayed keyboard input replay")
            }
            Self::KeyboardBufferOverflow => {
                f.write_str("delayed keyboard input exceeded the safe buffer capacity")
            }
            Self::KeyboardDelayExpired => f.write_str("keyboard hold deadline expired"),
            Self::UnsupportedPlatform => {
                f.write_str("keyboard hook and input are available only on Windows")
            }
        }
    }
}

impl std::error::Error for InputError {}

#[cfg(windows)]
mod windows_impl;

#[cfg(windows)]
pub use windows_impl::{Hook, KeyboardDelayGuard, element_window_relation, wake_input_barrier, fail_input_barrier, native_preview_gate_diagnostics};

#[cfg(not(windows))]
pub struct Hook;

#[cfg(not(windows))]
pub struct KeyboardDelayGuard;

#[cfg(not(windows))]
impl KeyboardDelayGuard {
    pub fn finish(&mut self) -> Result<(), InputError> {
        Ok(())
    }
}

#[cfg(not(windows))]
impl Hook {
    pub fn start() -> (Self, std::sync::mpsc::Receiver<HookEvent>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = tx.send(HookEvent::State(HookState::Unavailable {
            reason: "Windows keyboard hook is unavailable on this platform".into(),
        }));
        (Self, rx)
    }

    pub fn publish(&self, _snapshot: writepilot_core::keys::KeySnapshot) {}
    pub fn set_rewrite_source(&self, _source: Option<writepilot_core::keys::RewriteSource>) {}
    pub fn publish_presented(&self, _snapshot: writepilot_core::keys::KeySnapshot, _checks: PresentationChecks) {}

    pub fn set_compatibility(&self, _applications: Vec<String>) {}

    /// Input on this platform is already passed through.
    pub fn set_quiet(&self, _quiet: bool) {}

    pub fn insert_text(&self, _text: &str, _target: &Target) -> Result<(), InputError> {
        Err(InputError::UnsupportedPlatform)
    }

    pub fn insert_text_delayed(&self, _text: &str, _target: &Target) -> Result<(), InputError> {
        Err(InputError::UnsupportedPlatform)
    }

    pub fn delay_user_keyboard(&self) -> KeyboardDelayGuard {
        KeyboardDelayGuard
    }

    pub fn delay_user_keyboard_for(&self, _duration: std::time::Duration) -> KeyboardDelayGuard {
        KeyboardDelayGuard
    }

    pub fn release_accept_hold(&self) -> Result<(), InputError> {
        Ok(())
    }

    pub fn send_chord(
        &self,
        _chord: writepilot_core::keys::Chord,
        _target: &Target,
    ) -> Result<(), InputError> {
        Err(InputError::UnsupportedPlatform)
    }

    pub fn send_paste_delayed(&self, _target: &Target) -> Result<(), InputError> {
        Err(InputError::UnsupportedPlatform)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        element_process_matches, is_target_check_timeout, needs_lightweight_tab_check, InputError,
        logic::{
            BufferedKey, ElementWindowRelation, KeyboardDelayState, ModifierState, TargetIdentity,
            HookInputClass, Watchdog, classify_hook_input, normalize_scan_code, process_key,
            utf16_key_events,
        },
        now_ms,
    };
    use writepilot_core::keys::{CTRL, KeyEvent, KeyGate, KeySnapshot, Mods, Offered, SCAN_TAB};

    #[test]
    fn hook_notice_codes_are_unique_and_text_free() {
        use super::HookNotice;
        use std::collections::HashSet;

        assert_eq!(HookNotice::ALL.len(), 11);
        let mut codes = HashSet::new();
        for notice in HookNotice::ALL {
            let code = notice.code();
            assert!(!code.is_empty(), "empty code for {notice:?}");
            assert!(
                code.bytes().all(|byte| byte.is_ascii_lowercase() || byte == b'_'),
                "invalid code for {notice:?}: {code}",
            );
            assert!(codes.insert(code), "duplicate notice code: {code}");
        }
    }

    fn key(scan: u16, down: bool, own: bool) -> KeyEvent {
        KeyEvent {
            scan,
            numpad: None,
            down,
            mods: Mods::default(),
            own,
        }
    }

    #[test]
    fn passed_key_observation_distinguishes_only_known_text_free_navigation() {
        use super::{HookEvent, passed_key_event};
        for scan in [0x1d, 0xe01d, 0x2a, 0x36, 0x38, 0xe038, 0xe05b, 0xe05c, 0x3a] {
            assert_eq!(passed_key_event(key(scan, true, false), 100), None);
        }
        for shift in [false, true] {
            let alt_tab = KeyEvent { mods: Mods { alt: true, shift, ..Mods::default() }, ..key(SCAN_TAB, true, false) };
            assert_eq!(passed_key_event(alt_tab, 100), Some(HookEvent::FocusNavigation { at_ms: 100 }));
        }
        // keys that cannot type into the field (the screen snip keys among them)
        let win = Mods { win: true, ..Mods::default() };
        for event in [
            KeyEvent { mods: win, ..key(0x1f, true, false) },
            KeyEvent { mods: Mods { shift: true, ..win }, ..key(0x1f, true, false) },
            KeyEvent { mods: Mods { ctrl: true, ..win }, ..key(0xe04b, true, false) },
            KeyEvent { mods: Mods { alt: true, ..win }, ..key(SCAN_TAB, true, false) },
            key(0xe037, true, false),
            KeyEvent { mods: CTRL, ..key(0xe037, true, false) },
            KeyEvent { mods: Mods { alt: true, ..Mods::default() }, ..key(0x54, true, false) },
        ] {
            assert_eq!(passed_key_event(event, 100), Some(HookEvent::FocusNavigation { at_ms: 100 }), "{event:?}");
        }
        for event in [
            key(SCAN_TAB, true, false), key(0x1c, true, false), key(0x1e, true, false),
            KeyEvent { mods: CTRL, ..key(0x1e, true, false) },
            KeyEvent { mods: Mods { shift: true, ..Mods::default() }, ..key(SCAN_TAB, true, false) },
            KeyEvent { mods: Mods { ctrl: true, alt: true, ..Mods::default() }, ..key(SCAN_TAB, true, false) },
            KeyEvent { mods: CTRL, ..key(0x2f, true, false) },
            KeyEvent { mods: Mods { ctrl: true, alt: true, ..Mods::default() }, ..key(0x1e, true, false) },
        ] {
            assert_eq!(passed_key_event(event, 100), Some(HookEvent::KeyPassed { at_ms: 100 }), "{event:?}");
        }
        assert_eq!(passed_key_event(key(0x1e, false, false), 100), None);
        assert_eq!(passed_key_event(key(0x1e, true, true), 100), None);
    }

    #[test]
    fn a_bounded_check_hands_the_gate_its_shown_end_and_an_unbounded_one_all_or_nothing() {
        use super::{PresentationCheck, PresentationChecks};
        use writepilot_core::keys::PresentationVisibility;
        let with = |check: PresentationCheck| PresentationChecks { offered: Some(check), ..Default::default() }.visibility();
        assert_eq!(with(PresentationCheck::bounded(7, || Some(10))),
            PresentationVisibility { offered: true, offered_end: 10, swap: false, pick: false });
        assert_eq!(with(PresentationCheck::bounded(7, || None)), PresentationVisibility::NONE);
        assert_eq!(with(PresentationCheck::new(7, || true)),
            PresentationVisibility { offered: true, offered_end: usize::MAX, swap: false, pick: false });
        assert_eq!(with(PresentationCheck::new(7, || false)), PresentationVisibility::NONE);
    }

    #[test]
    fn scoped_panel_clear_is_requested_before_pass_observation_without_runtime_poll() {
        use super::{HookEvent, PresentationCheck, PresentationChecks, Target, observe_passed_key};
        use std::sync::{Arc, atomic::{AtomicU64, Ordering}};
        let requested = Arc::new(AtomicU64::new(0));
        let output = requested.clone();
        let check = PresentationCheck::new(7, || true).with_panel_clearer(move |generation| {
            output.store(generation, Ordering::Release); true
        });
        let checks = PresentationChecks { target: Some(Target { foreground: 1, focus: 2, pid: 3,
            element_id: vec![4] }), offered: Some(check), ..Default::default() };
        let observation = observe_passed_key(Some(&checks), key(0x1e, true, false), Some((1, 2, 3)), 100);
        assert_eq!(requested.load(Ordering::Acquire), 7, "clear request precedes queued runtime observation and native pass");
        assert_eq!(observation, Some(HookEvent::KeyPassed { at_ms: 100 }));
        for target in [None, Some((9, 2, 3)), Some((1, 9, 3)), Some((1, 2, 9))] {
            requested.store(0, Ordering::Release);
            assert_eq!(observe_passed_key(Some(&checks), key(0x1e, true, false), target, 100), observation);
            assert_eq!(requested.load(Ordering::Acquire), 0, "foreign/missing target is fail-open without clearing");
        }
        for event in [key(0x1e, false, false), key(0x1e, true, true), key(0x2a, true, false),
            KeyEvent { mods: Mods { alt: true, ..Mods::default() }, ..key(SCAN_TAB, true, false) },
            KeyEvent { mods: Mods { win: true, shift: true, ..Mods::default() }, ..key(0x1f, true, false) },
            key(0xe037, true, false)] {
            requested.store(0, Ordering::Release);
            observe_passed_key(Some(&checks), event, Some((1, 2, 3)), 100);
            assert_eq!(requested.load(Ordering::Acquire), 0, "non-edit/navigation transition never clears");
        }
    }

    #[test]
    fn failed_or_ineligible_panel_clear_keeps_ordinary_input_and_acceptance_visibility() {
        use super::{HookEvent, PresentationCheck, PresentationChecks, Target, observe_passed_key};
        let checks = PresentationChecks { target: Some(Target { foreground: 1, focus: 2, pid: 3,
            element_id: vec![4] }), offered: Some(PresentationCheck::new(7, || true).with_panel_clearer(|_| false)), ..Default::default() };
        assert_eq!(observe_passed_key(Some(&checks), key(0x1e, true, false), Some((1, 2, 3)), 100), Some(HookEvent::KeyPassed { at_ms: 100 }));
        assert!(checks.visibility_for(1, 2, 3).offered, "posting failure does not revoke the offer or consume input");
        let invisible = PresentationChecks { offered: Some(PresentationCheck::new(8, || false).with_panel_clearer(|_| panic!("unacknowledged"))), ..checks };
        observe_passed_key(Some(&invisible), key(0x1e, true, false), Some((1, 2, 3)), 100);
    }

    #[test]
    fn modifiers_follow_physical_down_and_up_events() {
        let mut state = ModifierState::default();
        state.update(key(0x1D, true, false));
        assert_eq!(state.mods(), CTRL);
        state.update(key(0x20, true, false));
        assert_eq!(state.mods(), CTRL);
        state.update(key(0x1D, false, false));
        assert_eq!(state.mods(), Mods::default());
    }

    #[test]
    fn a_win_whose_release_was_missed_is_dropped_when_the_system_says_it_is_up() {
        use super::{HookEvent, passed_key_event};
        let letter = |state: &ModifierState| KeyEvent { mods: state.mods(), ..key(0x1e, true, false) };
        // Win down seen, its release lost (secure desktop, UAC, a removed hook): typing must stay typing.
        let mut stuck = ModifierState::default();
        stuck.update(key(0xE05B, true, false));
        stuck.update(key(0x2A, true, false));
        assert!(stuck.resync_win(|| false));
        assert_eq!(stuck.mods(), Mods { shift: true, ..Mods::default() });
        assert_eq!(passed_key_event(letter(&stuck), 100), Some(HookEvent::KeyPassed { at_ms: 100 }));
        // A Win the system still holds stays: Win+Shift+S is the screen snip.
        let mut held = ModifierState::default();
        held.update(key(0xE05C, true, false));
        held.update(key(0x2A, true, false));
        assert!(!held.resync_win(|| true));
        let snip = KeyEvent { mods: held.mods(), ..key(0x1f, true, false) };
        assert_eq!(passed_key_event(snip, 100), Some(HookEvent::FocusNavigation { at_ms: 100 }));
        // Without a believed Win the system is not asked.
        assert!(!ModifierState::default().resync_win(|| panic!("asked without a held Win")));
    }

    #[test]
    fn numpad_vk_is_preserved_as_a_digit_and_navigation_is_not() {
        use super::logic::numpad_key;

        // Num Lock on: VK_NUMPAD2 (0x62), scan 0x50.
        let numpad_two = KeyEvent { scan: 0x50, numpad: numpad_key(0x62), down: true, mods: Mods::default(), own: false };
        assert_eq!(numpad_two.numpad, Some(2));
        // Extended VK_DOWN (0x28), same scan code, is navigation.
        let arrow_down = KeyEvent { scan: 0x50, numpad: numpad_key(0x28), down: true, mods: Mods::default(), own: false };
        assert_eq!(arrow_down.numpad, None);
    }

    #[test]
    fn modifier_state_ignores_own_and_distinguishes_right_control() {
        let mut state = ModifierState::default();
        state.update(key(0x1D, true, true));
        assert_eq!(state.mods(), Mods::default());
        state.update(key(0xE01D, true, false));
        assert!(state.mods().ctrl);
        state.update(key(0xE01D, false, false));
        assert_eq!(state.mods(), Mods::default());
    }

    #[test]
    fn utf16_input_events_keep_surrogates_and_newlines_in_one_unbuffered_sequence() {
        let state = KeyboardDelayState::default();
        let events = utf16_key_events("a😀\nb");
        assert_eq!(
            events,
            vec![
                (0x0061, false),
                (0x0061, true),
                (0xD83D, false),
                (0xD83D, true),
                (0xDE00, false),
                (0xDE00, true),
                (0x000A, false),
                (0x000A, true),
                (0x0062, false),
                (0x0062, true),
            ]
        );
        assert!(!state.active.load(std::sync::atomic::Ordering::Acquire));
    }

    #[test]
    fn extended_home_scan_code_is_e047_and_low_byte_is_preserved() {
        assert_eq!(normalize_scan_code(0x0147, true), 0xE047);
        assert_eq!(normalize_scan_code(0x0147, false), 0x0047);
    }

    #[test]
    fn vk_packet_is_text_while_physical_keys_keep_their_scan_codes() {
        for scan_code in [0x0029, 0x0401, 0x0436] {
            assert_eq!(
                classify_hook_input(0xE7, scan_code, 0),
                HookInputClass::Text,
                "VK_PACKET scan {scan_code:#06x} is text, not a key binding or modifier"
            );
        }
        assert_eq!(
            classify_hook_input(0xC0, 0x29, 0),
            HookInputClass::Key(writepilot_core::keys::SCAN_ABOVE_TAB)
        );
        assert_eq!(
            classify_hook_input(0xA1, 0x36, 0),
            HookInputClass::Modifier(0x36)
        );
    }

    #[test]
    fn watchdog_reinstalls_after_two_consecutive_missed_probes() {
        let mut watchdog = Watchdog::new(0);
        assert!(!watchdog.tick(749, false));
        assert!(!watchdog.tick(750, false));
        assert!(!watchdog.tick(1_499, false));
        assert!(watchdog.tick(1_500, false));
    }

    #[test]
    fn lightweight_replay_check_is_only_for_target_check_timeouts() {
        assert!(is_target_check_timeout(&InputError::TargetCheckTimedOut));
        assert!(is_target_check_timeout(&InputError::TargetCheckTimedOutWithDetails(
            "slow UIA".into()
        )));
        assert!(!is_target_check_timeout(&InputError::TargetChanged("different field")));
        assert!(!is_target_check_timeout(&InputError::TargetCheckUnavailable(
            "reader stopped".into()
        )));
    }

    #[test]
    fn lightweight_timeout_fallback_is_limited_to_returned_tab() {
        let timeout = InputError::TargetCheckTimedOut;
        let tab = writepilot_core::keys::Chord::new(
            writepilot_core::keys::SCAN_TAB,
            writepilot_core::keys::Mods::default(),
        );
        let backspace = writepilot_core::keys::Chord::new(
            0x0E,
            writepilot_core::keys::Mods::default(),
        );
        assert!(needs_lightweight_tab_check(&tab, &timeout, "Edit"));
        assert!(!needs_lightweight_tab_check(&backspace, &timeout, "Edit"));
        assert!(!needs_lightweight_tab_check(
            &tab,
            &InputError::TargetCheckUnavailable("reader failed".into()),
            "Edit"
        ));
    }

    #[test]
    fn tab_timeout_does_not_fall_back_for_two_fields_in_one_browser_window() {
        let target_a = TargetIdentity {
            foreground: 10,
            focus: 11,
            pid: 12,
            element_id: vec![1, 2],
            element_window: ElementWindowRelation::Same,
        };
        let target_b = TargetIdentity {
            element_id: vec![1, 3],
            ..target_a.clone()
        };
        assert!(target_a.matches_window_process(&target_b));
        assert!(!target_a.matches(&target_b));

        let tab = writepilot_core::keys::Chord::new(
            writepilot_core::keys::SCAN_TAB,
            writepilot_core::keys::Mods::default(),
        );
        assert!(!needs_lightweight_tab_check(
            &tab,
            &InputError::TargetCheckTimedOut,
            "Chrome_RenderWidgetHostHWND",
        ));
    }

    #[test]
    fn physical_event_between_replay_batches_stays_buffered_until_replay_drains() {
        let state = KeyboardDelayState::default();
        state.begin();
        let original = BufferedKey {
            scan: 0x1E,
            down: true,
            numpad: None,
            extended: false,
            replay: None,
        };
        let interleaved = BufferedKey {
            scan: 0x1E,
            down: false,
            numpad: None,
            extended: false,
            replay: None,
        };
        assert!(state.record_at(original, 1));

        let first_batch = state.take_replay_batch();
        assert_eq!(first_batch, vec![original]);
        assert!(state.active.load(std::sync::atomic::Ordering::Acquire));

        // This is the callback that can arrive after the initial batch was extracted but
        // before SendInput has replayed it.
        assert!(state.record_at(interleaved, 2));
        assert_eq!(state.finish_replay_batch(), Some(vec![interleaved]));
        assert!(state.active.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(state.finish_replay_batch(), None);
        assert!(!state.active.load(std::sync::atomic::Ordering::Acquire));
    }

    #[test]
    fn successful_probe_resets_consecutive_miss_count() {
        let mut watchdog = Watchdog::new(0);
        assert!(!watchdog.tick(750, false));
        assert!(!watchdog.tick(1_500, true));
        assert!(!watchdog.tick(2_250, false));
    }

    #[test]
    fn target_comparison_includes_foreground_focus_process_and_element() {
        let expected = TargetIdentity {
            foreground: 10,
            focus: 11,
            pid: 12,
            element_id: vec![1, 4, 9],
            element_window: ElementWindowRelation::Same,
        };
        assert!(expected.matches(&expected));
        assert!(!expected.matches(&TargetIdentity {
            foreground: 20,
            ..expected.clone()
        }));
        assert!(!expected.matches(&TargetIdentity {
            focus: 20,
            ..expected.clone()
        }));
        assert!(!expected.matches(&TargetIdentity {
            pid: 20,
            ..expected.clone()
        }));
        assert!(!expected.matches(&TargetIdentity {
            element_id: vec![1, 4, 10],
            ..expected
        }));
    }

    #[test]
    fn compatibility_target_comparison_checks_windows_and_process_without_runtime_id() {
        let expected = TargetIdentity {
            foreground: 10,
            focus: 11,
            pid: 12,
            element_id: vec![1],
            element_window: ElementWindowRelation::Same,
        };
        let current = TargetIdentity {
            element_id: Vec::new(),
            element_window: ElementWindowRelation::Unspecified,
            ..expected.clone()
        };
        assert!(expected.matches_window_process(&current));
        assert!(!expected.matches_window_process(&TargetIdentity { pid: 13, ..current }));
    }

    #[test]
    fn target_comparison_accepts_only_same_or_related_element_windows() {
        let expected = TargetIdentity {
            foreground: 10,
            focus: 11,
            pid: 12,
            element_id: vec![1, 4, 9],
            element_window: ElementWindowRelation::Same,
        };
        for relation in [
            ElementWindowRelation::Unspecified,
            ElementWindowRelation::Same,
            ElementWindowRelation::AncestorOrDescendant,
        ] {
            assert!(expected.matches_in_window_tree(&expected, relation,));
        }
        assert!(!expected.matches_in_window_tree(&expected, ElementWindowRelation::Different,));
        assert!(!expected.matches_in_window_tree(
            &TargetIdentity {
                pid: 99,
                ..expected.clone()
            },
            ElementWindowRelation::Same,
        ));
    }

    #[test]
    fn zero_element_process_id_uses_the_focused_window_process() {
        assert!(element_process_matches(7360, 7360, 0));
        assert!(!element_process_matches(7360, 8176, 0));
    }

    #[test]
    fn nonzero_element_process_id_must_match_the_expected_process() {
        assert!(element_process_matches(7360, 7360, 7360));
        assert!(!element_process_matches(7360, 7360, 8176));
        assert!(!element_process_matches(7360, 7360, -1));
    }

    #[test]
    fn expired_snapshot_does_not_swallow_tab_on_shared_clock() {
        let mut gate = KeyGate::default();
        gate.publish(KeySnapshot {
            offered: Some(Offered {
                lineage: 1,
                start: 0,
                words: vec![(10, false)],
                end: 10,
                esc: true,
            }),
            valid_until: now_ms().saturating_sub(1),
            ..KeySnapshot::default()
        });
        let decision = process_key(
            &mut gate,
            KeyEvent {
                scan: SCAN_TAB,
                down: true,
                mods: Mods::default(),
                numpad: None, own: false,
            },
        );
        assert_eq!(decision, writepilot_core::keys::Decision::Pass);
    }

    #[test]
    fn packet_text_makes_visible_suggestion_stale_before_tab() {
        let mut gate = KeyGate::default();
        gate.publish(KeySnapshot {
            offered: Some(Offered { lineage: 9, start: 0, words: vec![(5, false)], end: 5, esc: true }),
            valid_until: now_ms() + 1000,
            ..KeySnapshot::default()
        });
        gate.text_passed(); // VK_PACKET carrying literal "w"; no binding lookup.
        assert_eq!(process_key(&mut gate, KeyEvent { scan: SCAN_TAB, down: true, mods: Mods::default(), numpad: None, own: false }), writepilot_core::keys::Decision::Pass);
    }

    #[test]
    fn shared_clock_is_monotonic() {
        let first = now_ms();
        assert!(now_ms() >= first);
    }

    #[test]
    fn keyboard_delay_buffers_physical_key_transitions_in_order() {
        let state = KeyboardDelayState::default();
        state.begin();
        let down = BufferedKey {
            scan: 0x1E,
            down: true,
            numpad: None,
            extended: false,
            replay: None,
        };
        let up = BufferedKey {
            down: false,
            ..down
        };
        assert!(state.record(down));
        assert!(state.record(up));
        assert_eq!(state.finish(), (vec![down, up], false, false));
        assert!(!state.active.load(std::sync::atomic::Ordering::Acquire));
    }

    #[test]
    fn expired_keyboard_delay_stops_mode_and_returns_complete_ordered_buffer() {
        let state = KeyboardDelayState::default();
        state.begin();
        let first = BufferedKey {
            scan: 0x1E,
            down: true,
            numpad: None,
            extended: false,
            replay: None,
        };
        let second = BufferedKey {
            scan: 0x30,
            down: true,
            numpad: None,
            extended: false,
            replay: None,
        };
        let third = BufferedKey {
            scan: 0x1E,
            down: false,
            numpad: None,
            extended: false,
            replay: None,
        };
        state.set_deadline_for_test(0);
        assert!(state.record_at(first, 1));
        assert!(state.active.load(std::sync::atomic::Ordering::Acquire));
        assert!(state.take_abort_request());
        assert!(state.record_at(second, 2));
        assert!(state.record_at(third, 3));
        assert_eq!(state.finish(), (vec![first, second, third], false, true));
        assert!(!state.active.load(std::sync::atomic::Ordering::Acquire));
    }

    #[test]
    fn timer_expiry_requests_replay_without_another_key_event() {
        let state = KeyboardDelayState::default();
        let generation = state.begin();
        assert!(state.expire(generation));
        assert!(state.take_abort_request());
        assert!(state.finish().2);
    }

    #[test]
    fn stale_timer_generation_cannot_expire_a_new_delay() {
        let state = KeyboardDelayState::default();
        let stale = state.begin();
        state.finish();
        let current = state.begin();
        assert!(!state.expire(stale));
        assert!(state.expire(current));
    }

    #[test]
    fn overflowing_keyboard_delay_stops_and_returns_entire_ordered_buffer() {
        let state = KeyboardDelayState::default();
        state.begin();
        state.set_deadline_for_test(u64::MAX);
        let keys: Vec<_> = (0..513)
            .map(|index| BufferedKey {
                scan: index as u16,
                down: index % 2 == 0,
                numpad: None,
                extended: false,
                replay: None,
            })
            .collect();
        for (index, key) in keys.iter().copied().enumerate() {
            assert!(state.record_at(key, index as u64));
        }
        assert!(state.active.load(std::sync::atomic::Ordering::Acquire));
        assert!(state.take_abort_request());
        let (replayed, overflowed, expired) = state.finish();
        assert_eq!(replayed, keys);
        assert!(overflowed);
        assert!(!expired);
    }
}

#[cfg(test)]
mod acceptance_outcome_tests {
    use super::*;
    #[test]
    fn only_zero_send_proves_fallback_is_safe() {
        assert_eq!(AcceptOutcome::sent(Err(InputError::InputPartiallyRejected { sent: 0, expected: 4 })).mutation, MutationRisk::None);
        assert_eq!(AcceptOutcome::sent(Err(InputError::InputPartiallyRejected { sent: 2, expected: 4 })).mutation, MutationRisk::Possible);
        assert_eq!(AcceptOutcome::sent(Err(InputError::InputRejected)).mutation, MutationRisk::Possible);
        assert_eq!(AcceptOutcome::sent(Ok(())).mutation, MutationRisk::Possible);
    }
}


#[cfg(test)]
mod acceptance_phase_tests {
    use super::AcceptCancellation;

    #[test]
    fn context_cancellation_and_commit_have_one_winner() {
        for _ in 0..100 {
            let phase = AcceptCancellation::default();
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let other = phase.clone();
            let gate = barrier.clone();
            let commit = std::thread::spawn(move || { gate.wait(); other.begin_mutation() });
            barrier.wait();
            let cancelled = phase.cancel_before_mutation();
            assert_ne!(cancelled, commit.join().unwrap());
            assert_eq!(phase.cancelled(), cancelled);
        }
    }

    #[test]
    fn zero_input_allows_retry_but_never_clears_cancellation() {
        let phase = AcceptCancellation::default();
        assert!(phase.begin_mutation());
        assert!(!phase.cancel_before_mutation());
        phase.no_input_sent();
        assert!(phase.begin_mutation());
        phase.cancel();
        phase.no_input_sent();
        assert!(phase.cancelled());
        assert!(!phase.begin_mutation());
    }
}
