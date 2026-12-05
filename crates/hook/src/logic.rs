#[cfg(any(windows, test))]
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};
#[cfg(any(windows, test))]
use writepilot_core::keys::{Command, Decision, KeyEvent, KeyGate, RewriteSource};

#[cfg(any(windows, test))]
use writepilot_core::keys::Mods;

#[cfg(any(windows, test))]
pub(crate) fn initial_cleanup_transitions(current: u64) -> u64 {
    current & !1
}

#[cfg(any(windows, test))]
pub(crate) fn reconcile_cleanup_transitions(
    seen: u64,
    current: u64,
) -> (u64, [Option<crate::BarrierState>; 2]) {
    use crate::BarrierState::{CleanupUnconfirmed, Clear};

    if seen == current {
        return (current, [None, None]);
    }
    let (previous, latest) = if current & 1 == 0 {
        (CleanupUnconfirmed, Clear)
    } else {
        (Clear, CleanupUnconfirmed)
    };
    if (seen ^ current) & 1 == 0 {
        (current, [Some(previous), Some(latest)])
    } else {
        (current, [Some(latest), None])
    }
}

#[cfg(test)]
mod cleanup_transition_tests {
    use super::reconcile_cleanup_transitions;
    use crate::{BarrierState, CleanupTransitions, InputBarrier};
    use BarrierState::{CleanupUnconfirmed, Clear};

    #[derive(Default)]
    struct FakeBarrier(CleanupTransitions);

    impl FakeBarrier {
        fn cleanup_result(&self, unconfirmed: bool) {
            self.0.set_unconfirmed(unconfirmed);
        }

        fn reconcile(&self, seen: &mut u64) -> Vec<BarrierState> {
            let (current, events) = reconcile_cleanup_transitions(*seen, self.cleanup_transitions());
            *seen = current;
            events.into_iter().flatten().collect()
        }
    }

    impl InputBarrier for FakeBarrier {
        fn active(&self) -> bool { false }
        fn clearing(&self) -> bool { false }
        fn blocks(&self, _: isize, _: isize, _: u32) -> bool { false }
        fn request_clear(&self) {}
        fn cleanup_transitions(&self) -> u64 { self.0.get() }
    }

    #[test]
    fn cleanup_counter_advances_only_on_transitions() {
        let counter = CleanupTransitions::new();
        assert_eq!(counter.get(), 0);
        assert!(counter.set_unconfirmed(true));
        assert_eq!(counter.get(), 1);
        assert!(!counter.set_unconfirmed(true));
        assert_eq!(counter.get(), 1);
        assert!(counter.set_unconfirmed(false));
        assert_eq!(counter.get(), 2);
        assert!(counter.set_unconfirmed(true));
        assert_eq!(counter.get(), 3);
    }

    #[test]
    fn cleanup_retries_report_once_and_ready_requires_a_transition() {
        let barrier = FakeBarrier::default();
        let mut seen = 0;
        let mut events = Vec::new();
        for _ in 0..20 {
            barrier.cleanup_result(true);
            events.extend(barrier.reconcile(&mut seen));
        }
        assert_eq!(barrier.cleanup_transitions(), 1);
        assert_eq!(events, [CleanupUnconfirmed]);
        assert_eq!(barrier.reconcile(&mut seen), []); // READY without cleanup.

        barrier.cleanup_result(false);
        assert_eq!(barrier.cleanup_transitions(), 2);
        assert_eq!(barrier.reconcile(&mut seen), [Clear]);
        assert_eq!(barrier.reconcile(&mut seen), []);
    }

    #[test]
    fn missed_cleanup_episodes_report_at_most_two_events_in_order() {
        let barrier = FakeBarrier::default();
        let mut seen = 0;
        barrier.cleanup_result(true);
        barrier.cleanup_result(false);
        assert_eq!(barrier.reconcile(&mut seen), [CleanupUnconfirmed, Clear]);

        for _ in 0..20 {
            barrier.cleanup_result(true);
            barrier.cleanup_result(false);
        }
        assert_eq!(barrier.reconcile(&mut seen), [CleanupUnconfirmed, Clear]);

        barrier.cleanup_result(true);
        assert_eq!(barrier.reconcile(&mut seen), [CleanupUnconfirmed]);
        for _ in 0..20 {
            barrier.cleanup_result(false);
            barrier.cleanup_result(true);
        }
        assert_eq!(barrier.reconcile(&mut seen), [Clear, CleanupUnconfirmed]);
        assert_eq!(barrier.reconcile(&mut seen), []);
    }

    #[test]
    fn startup_reports_only_an_ongoing_cleanup_failure() {
        let barrier = FakeBarrier::default();
        for _ in 0..6 {
            barrier.cleanup_result(true);
            barrier.cleanup_result(false);
        }
        for (unconfirmed, current, expected) in [
            (false, 12, &[][..]),
            (true, 13, &[CleanupUnconfirmed][..]),
        ] {
            barrier.cleanup_result(unconfirmed);
            assert_eq!(barrier.cleanup_transitions(), current);
            let mut seen = super::initial_cleanup_transitions(barrier.cleanup_transitions());
            assert_eq!(barrier.reconcile(&mut seen), expected);
            assert_eq!(barrier.reconcile(&mut seen), []);
        }
    }
}

#[cfg(any(windows, test))]
pub(crate) fn process_key(gate: &mut KeyGate, event: KeyEvent) -> Decision {
    gate.decide(event, crate::now_ms())
}

#[cfg(any(windows, test))]
#[derive(Debug, Default)]
pub(crate) struct ModifierState {
    down: Vec<u16>,
}

#[cfg(any(windows, test))]
impl ModifierState {
    pub(crate) fn update(&mut self, event: KeyEvent) {
        if event.own {
            return;
        }
        let scan = event.scan;
        if !matches!(
            scan,
            0x1D | 0xE01D | 0x2A | 0x36 | 0x38 | 0xE038 | 0xE05B | 0xE05C | 0x3A
        ) {
            return;
        }
        if event.down {
            if !self.down.contains(&scan) {
                self.down.push(scan);
            }
        } else if let Some(index) = self.down.iter().position(|held| *held == scan) {
            self.down.swap_remove(index);
        }
    }

    /// Drop a Win the hook never saw released (secure desktop, UAC, a removed hook) when the system says
    /// neither Win is down; `held` is asked only while Win is believed held. Returns whether Win was dropped.
    pub(crate) fn resync_win(&mut self, held: impl FnOnce() -> bool) -> bool {
        if !self.mods().win || held() { return false; }
        self.down.retain(|scan| !matches!(scan, 0xE05B | 0xE05C));
        true
    }

    pub(crate) fn mods(&self) -> Mods {
        Mods {
            ctrl: self.down.iter().any(|scan| matches!(scan, 0x1D | 0xE01D)),
            alt: self.down.iter().any(|scan| matches!(scan, 0x38 | 0xE038)),
            shift: self.down.iter().any(|scan| matches!(scan, 0x2A | 0x36)),
            win: self.down.iter().any(|scan| matches!(scan, 0xE05B | 0xE05C)),
        }
    }
}

#[cfg(any(windows, test))]
pub(crate) fn utf16_key_events(text: &str) -> Vec<(u16, bool)> {
    text.encode_utf16()
        .flat_map(|unit| [(unit, false), (unit, true)])
        .collect()
}

#[cfg(any(windows, test))]
pub(crate) fn normalize_scan_code(scan: u16, extended: bool) -> u16 {
    (scan & 0x00FF) | if extended { 0xE000 } else { 0 }
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HookInputClass {
    Text,
    Key(u16),
    Modifier(u16),
}

#[cfg(any(windows, test))]
pub(crate) fn numpad_key(vk_code: u32) -> Option<u8> {
    match vk_code {
        0x60 => Some(10),
        0x61..=0x69 => Some((vk_code - 0x60) as u8),
        _ => None,
    }
}

#[cfg(any(windows, test))]
pub(crate) fn classify_hook_input(vk_code: u32, scan_code: u32, flags: u32) -> HookInputClass {
    const VK_PACKET: u32 = 0xE7;
    const LLKHF_EXTENDED: u32 = 0x01;

    if vk_code == VK_PACKET {
        HookInputClass::Text
    } else {
        let scan = normalize_scan_code(scan_code as u16, flags & LLKHF_EXTENDED != 0);
        if matches!(scan, 0x1D | 0xE01D | 0x2A | 0x36 | 0x38 | 0xE038 | 0xE05B | 0xE05C | 0x3A)
        {
            HookInputClass::Modifier(scan)
        } else {
            HookInputClass::Key(scan)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetIdentity {
    pub foreground: isize,
    pub focus: isize,
    pub pid: u32,
    pub element_id: Vec<i32>,
    pub element_window: ElementWindowRelation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElementWindowRelation {
    Unspecified,
    Same,
    AncestorOrDescendant,
    Different,
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BufferedKey {
    pub scan: u16,
    pub down: bool,
    pub numpad: Option<u8>,
    pub extended: bool,
    pub replay: Option<ReplayStamp>,
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReplayTarget {
    pub foreground: isize,
    pub focus: isize,
    pub pid: u32,
}

#[cfg(any(windows, test))]
pub(crate) fn observe_rewrite_front(gate: &mut KeyGate, event: KeyEvent, target: Option<ReplayTarget>) {
    if event.down && !event.own && gate.rewrite_source().is_some() {
        gate.observe_front(target.map(|t| RewriteSource { foreground: t.foreground, pid: t.pid }));
    }
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReplayStamp {
    pub at_ms: u64,
    pub valid_until: u64,
    pub lineage: Option<u64>,
    pub shown_end: Option<usize>,
    pub target: ReplayTarget,
}

#[cfg(any(windows, test))]
pub(crate) fn capture_replay_stamp(
    snapshot: &writepilot_core::keys::KeySnapshot,
    at_ms: u64,
    target: ReplayTarget,
    shown: Option<usize>,
    acceptance_origin: Option<ReplayStamp>,
    current_target: Option<ReplayTarget>,
) -> ReplayStamp {
    if current_target != Some(target) {
        return ReplayStamp { at_ms, valid_until: 0, lineage: None, shown_end: None, target };
    }
    // Withdrawing the offer during insertion does not erase the origin of keys
    // already held for that acceptance. Its original freshness is never extended.
    if (shown.is_none() || snapshot.offered.is_none()) && let Some(origin) = acceptance_origin.filter(|origin|
        origin.target == target && origin.at_ms <= at_ms && at_ms < origin.valid_until) {
        return ReplayStamp { at_ms, ..origin };
    }
    ReplayStamp { at_ms, valid_until: snapshot.valid_until,
        lineage: snapshot.offered.as_ref().map(|offer| offer.lineage),
        shown_end: snapshot.offered.as_ref().and_then(|offer| shown.map(|end| offer.end.min(end))), target }
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AwaitHintReplay {
    Source(Option<ReplayTarget>),
    Returned,
}

#[cfg(any(windows, test))]
impl AwaitHintReplay {
    pub(crate) fn returned(&mut self, gate: &mut KeyGate, scan: u16) {
        gate.forget_held(scan);
        *self = Self::Returned;
    }

    pub(crate) fn replay_stamp(self, stamp: Option<ReplayStamp>) -> Option<ReplayStamp> {
        if self == Self::Returned { None } else { stamp }
    }
}

#[cfg(any(windows, test))]
pub(crate) fn acceptance_replay_origin(
    snapshot: &writepilot_core::keys::KeySnapshot,
    decision: &Decision,
    at_ms: u64,
    target: Option<ReplayTarget>,
    shown: Option<usize>,
) -> Option<ReplayStamp> {
    let lineage = match decision {
        Decision::Swallow(Some(Command::AcceptWord { lineage, .. } | Command::AcceptAll { lineage, .. })) => *lineage,
        _ => return None,
    };
    let target = target?;
    let stamp = capture_replay_stamp(snapshot, at_ms, target, Some(shown?), None, Some(target));
    (stamp.lineage == Some(lineage) && at_ms < stamp.valid_until).then_some(stamp)
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplayFocus { Current, ReleaseModifier, Suppress }

#[cfg(any(windows, test))]
pub(crate) fn modifier_scan(scan:u16)->Option<u16> {
    matches!(scan,0x1d|0xe01d|0x2a|0x36|0x38|0xe038|0xe05b|0xe05c).then_some(scan)
}

#[cfg(any(windows, test))]
pub(crate) fn released_modifier(scan:u16,physical:&ModifierState)->bool {
    modifier_scan(scan).is_some() && !physical.down.contains(&scan)
}

#[cfg(any(windows, test))]
pub(crate) fn replay_target_matches(
    stamp: Option<ReplayStamp>,
    target: Option<ReplayTarget>,
    await_hint: Option<AwaitHintReplay>,
) -> bool {
    match await_hint {
        Some(AwaitHintReplay::Returned) => true,
        // The overflow queue stores scans only. Its unstamped keys still
        // belong to the source of the waiting Tab.
        Some(AwaitHintReplay::Source(source)) if source.is_none() || source != target => false,
        _ => stamp.is_none_or(|stamp| target == Some(stamp.target)),
    }
}

#[cfg(any(windows, test))]
pub(crate) fn replay_focus(
    key: &BufferedKey,
    target: Option<ReplayTarget>,
    physical: &ModifierState,
    deferred_rewrite: bool,
    await_hint: Option<AwaitHintReplay>,
) -> ReplayFocus {
    if !deferred_rewrite && replay_target_matches(key.replay, target, await_hint) {
        return ReplayFocus::Current;
    }
    // Never resurrect an old down in a new application. A modifier release is
    // harmless only after the physical key is up; an older queued up must not
    // release a newer physical press of that exact left/right modifier.
    if !key.down && released_modifier(key.scan,physical) {ReplayFocus::ReleaseModifier}
    else {ReplayFocus::Suppress}
}

#[cfg(any(windows,test))]
#[derive(Debug,Default)]
pub(crate) struct BarrierReplayState {pub overflowed:bool,modifiers:Vec<u16>}
#[cfg(any(windows,test))]
impl BarrierReplayState {
    pub fn observe(&mut self,scan:Option<u16>,fits:bool){
        if let Some(scan)=scan.and_then(modifier_scan) && !self.modifiers.contains(&scan){self.modifiers.push(scan);}
        self.overflowed|=!fits;
    }
    pub fn releases(&self,physical:&ModifierState)->Vec<u16>{
        self.modifiers.iter().copied().filter(|scan|released_modifier(*scan,physical)).collect()
    }
}

#[cfg(test)]
mod barrier_overflow_tests {
    use super::*;
    #[test]
    fn overflowing_terminal_shift_up_cannot_replay_a_truncated_modifier_down(){
        let mut state=BarrierReplayState::default();
        let mut physical=ModifierState::default();
        let mut queued=Vec::new();
        let mut capture=|scan,down|{
            physical.update(KeyEvent{scan,down,numpad:None,mods:physical.mods(),own:false});
            let fits=queued.len()<512;
            state.observe(Some(scan),fits);
            if fits{queued.push((scan,down));}
        };
        capture(0x2a,true);
        for _ in 0..255{capture(0x1e,true);capture(0x1e,false);}
        capture(0x1e,true);capture(0x1e,false);capture(0x2a,false);
        assert_eq!(queued.len(),512);
        assert_eq!(queued[0],(0x2a,true));
        assert!(!queued.contains(&(0x2a,false)));
        assert!(state.overflowed,"incomplete packets must take the failure path, never normal replay");
        assert_eq!(state.releases(&physical),vec![0x2a]);
        physical.update(KeyEvent{scan:0x2a,down:true,numpad:None,mods:physical.mods(),own:false});
        assert!(state.releases(&physical).is_empty(),"a new real press in another window must remain down");
    }
}

#[cfg(test)]
mod replay_focus_tests {
    use super::*;
    fn target(pid:u32)->ReplayTarget{ReplayTarget{foreground:pid as isize,focus:pid as isize,pid}}
    fn key(scan:u16,down:bool)->BufferedKey{BufferedKey{scan,down,numpad:None,extended:scan>255,
        replay:Some(ReplayStamp{at_ms:1,valid_until:501,lineage:None,shown_end:None,target:target(1)})}}
    fn physical(state:&mut ModifierState,scan:u16,down:bool){state.update(KeyEvent{scan,down,numpad:None,mods:state.mods(),own:false});}
    #[test]
    fn old_alt_down_cannot_follow_its_physical_release_in_another_window(){
        let mut actual=ModifierState::default();
        physical(&mut actual,0x38,true);
        physical(&mut actual,0x38,false);
        assert_eq!(replay_focus(&key(0x38,true),Some(target(2)),&actual,false,None),ReplayFocus::Suppress);
        assert_eq!(replay_focus(&key(0x38,false),Some(target(2)),&actual,false,None),ReplayFocus::ReleaseModifier);
        assert_eq!(replay_focus(&key(0x0f,true),Some(target(2)),&actual,false,None),ReplayFocus::Suppress);
    }
    #[test]
    fn stale_release_preserves_a_new_physical_press_of_the_same_modifier(){
        let mut actual=ModifierState::default();
        for scan in [0x2a,0x38,0xe05b] {
            physical(&mut actual,scan,true); physical(&mut actual,scan,false); physical(&mut actual,scan,true);
            assert_eq!(replay_focus(&key(scan,false),Some(target(2)),&actual,false,None),ReplayFocus::Suppress);
            physical(&mut actual,scan,false);
            assert_eq!(replay_focus(&key(scan,false),Some(target(2)),&actual,false,None),ReplayFocus::ReleaseModifier);
        }
    }
    #[test]
    fn unchanged_source_and_unstamped_rewrite_delay_keep_existing_policy(){
        let actual=ModifierState::default();
        for down in [true,false] {
            let mut current=key(0x38,down);
            assert_eq!(replay_focus(&current,Some(target(1)),&actual,false,None),ReplayFocus::Current);
            current.replay=None;
            assert_eq!(replay_focus(&current,Some(target(2)),&actual,false,None),ReplayFocus::Current);
        }
    }

    #[test]
    fn unproven_rewrite_followers_only_release_physically_released_modifiers() {
        let mut actual = ModifierState::default();
        physical(&mut actual, 0x1d, true);
        for stamp in [key(0x1d, false).replay, None] {
            let queued = |scan, down| BufferedKey { scan, down, replay: stamp, ..key(scan, down) };
            for (scan, down) in [(0x20, true), (0x20, false), (0x2e, true), (0x1d, true), (0x1d, false)] {
                assert_eq!(
                    replay_focus(&queued(scan, down), Some(target(1)), &actual, true, None),
                    ReplayFocus::Suppress,
                    "identical native focus is not evidence about a deferred Rewrite's virtual source",
                );
            }
            assert_eq!(replay_focus(&queued(0x36, false), Some(target(1)), &actual, true, None), ReplayFocus::ReleaseModifier);
        }
    }

    #[test]
    fn proof_for_one_rewrite_chord_does_not_authorize_a_buffered_edit() {
        assert_eq!(replay_focus(&key(0x2e, true), Some(target(1)), &ModifierState::default(), true, None),
            ReplayFocus::Suppress);
    }
}

#[cfg(test)]
pub(crate) fn decide_replayed_key(
    gate: &mut KeyGate,
    event: KeyEvent,
    stamp: Option<ReplayStamp>,
    target: Option<ReplayTarget>,
    now: u64,
) -> Decision {
    decide_replayed_key_with_visibility(gate, event, stamp, target, now, writepilot_core::keys::PresentationVisibility::ALL)
}

#[cfg(any(windows, test))]
pub(crate) fn decide_replayed_key_with_visibility(
    gate: &mut KeyGate,
    event: KeyEvent,
    stamp: Option<ReplayStamp>,
    target: Option<ReplayTarget>,
    now: u64,
    visibility: writepilot_core::keys::PresentationVisibility,
) -> Decision {
    observe_rewrite_front(gate, event, target);
    let Some(stamp) = stamp else { return gate.decide_with_visibility(event, now, visibility) };
    if target != Some(stamp.target) {
        // A click/focus change is not a key event. Never revive a snapshot for another field.
        gate.publish(Default::default());
        return gate.decide(event, now);
    }
    let snapshot = gate.snapshot();
    let is_accept = [snapshot.bindings.accept_word, snapshot.bindings.accept_all]
        .into_iter().flatten().any(|chord| chord.scan == event.scan && chord.mods == event.mods);
    let same_offer = stamp.lineage.is_some()
        && snapshot.offered.as_ref().map(|o| o.lineage) == stamp.lineage;
    let at = if is_accept && same_offer && stamp.at_ms < stamp.valid_until {
        stamp.at_ms
    } else {
        now
    };
    gate.decide_with_visibility(event, at, visibility)
}

/// Consume only the first actionable press. A paired release already owned by
/// KeyGate may precede it; any transition that could reach the editor stays FIFO.
#[cfg(any(windows, test))]
pub(crate) fn confirmed_accept_head(
    gate: &mut KeyGate,
    candidate: writepilot_core::keys::KeySnapshot,
    queue: &[BufferedKey],
    target: ReplayTarget,
    mods: Mods,
    now: u64,
) -> Option<(usize, BufferedKey, Command)> {
    use writepilot_core::keys::PresentationVisibility;

    if gate.input_is_stale() || now >= candidate.valid_until { return None; }
    let lineage = candidate.offered.as_ref()?.lineage;
    let mut trial = gate.clone();
    for (index, key) in queue.iter().enumerate() {
        let stamp = key.replay?;
        if stamp.target != target { return None; }
        let event = KeyEvent { scan: key.scan, numpad: key.numpad, down: key.down, mods, own: false };
        if !key.down {
            if !writepilot_core::keys::is_modifier(key.scan)
                && trial.decide_with_visibility(event, stamp.at_ms, PresentationVisibility::NONE) == Decision::Swallow(None)
            {
                continue;
            }
            return None;
        }
        if stamp.lineage != Some(lineage) || stamp.at_ms >= stamp.valid_until { return None; }
        let mut proposed = trial.clone();
        proposed.publish(candidate);
        observe_rewrite_front(&mut proposed, event, Some(target));
        // Pair repeats by their physical time. Waiting for insertion can outlast
        // the missing-release timeout even for a repeat captured well before it.
        let decision = proposed.decide_with_visibility(event, stamp.at_ms, PresentationVisibility {
            offered: true, ..PresentationVisibility::NONE
        });
        let Decision::Swallow(Some(command @ (Command::AcceptWord { to, .. } | Command::AcceptAll { to, .. })))
            = decision else { return None };
        if to > stamp.shown_end? { return None; }
        // Only preceding releases are settled. The press stays provisional
        // until the runtime starts its insertion.
        *gate = trial;
        return Some((index + 1, *key, command));
    }
    None
}

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ReplayResult {
    Paused { send_failed: bool },
    Finished { send_failed: bool, overflowed: bool, expired: bool },
}

#[cfg(any(windows, test))]
#[derive(Debug)]
pub(crate) struct KeyboardDelayState {
    pub active: AtomicBool,
    events: Mutex<Vec<BufferedKey>>,
    buffered_press: AtomicBool,
    overflowed: AtomicBool,
    deadline_ms: AtomicU64,
    expired: AtomicBool,
    abort_requested: AtomicBool,
    message_posted: AtomicBool,
    pending: Vec<AtomicU64>,
    pending_len: AtomicUsize,
    writers: AtomicUsize,
    completion: AtomicU64,
    replay_requested: AtomicU64,
    replay_completed: AtomicU64,
    generation: AtomicU64,
    owners: AtomicUsize,
    delay_owners: AtomicUsize,
    accept_owners: AtomicUsize,
    acceptance: AtomicU64,
    #[cfg(windows)]
    timer_id: AtomicUsize,
    #[cfg(windows)]
    timer_generation: AtomicU64,
}

#[cfg(any(windows, test))]
impl Default for KeyboardDelayState {
    fn default() -> Self {
        Self {
            active: AtomicBool::new(false),
            events: Mutex::new(Vec::new()),
            buffered_press: AtomicBool::new(false),
            overflowed: AtomicBool::new(false),
            deadline_ms: AtomicU64::new(0),
            expired: AtomicBool::new(false),
            abort_requested: AtomicBool::new(false),
            message_posted: AtomicBool::new(false),
            pending: (0..512).map(|_| AtomicU64::new(0)).collect(),
            pending_len: AtomicUsize::new(0),
            writers: AtomicUsize::new(0),
            completion: AtomicU64::new(0),
            replay_requested: AtomicU64::new(0),
            replay_completed: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            owners: AtomicUsize::new(0),
            delay_owners: AtomicUsize::new(0),
            accept_owners: AtomicUsize::new(0),
            acceptance: AtomicU64::new(0),
            #[cfg(windows)]
            timer_id: AtomicUsize::new(0),
            #[cfg(windows)]
            timer_generation: AtomicU64::new(0),
        }
    }
}

#[cfg(any(windows, test))]
impl KeyboardDelayState {
    pub fn begin(&self) -> u64 {
        self.begin_for(300)
    }

    pub fn begin_for(&self, duration_ms: u64) -> u64 {
        if self.active.load(Ordering::Acquire) {
            self.owners.fetch_add(1, Ordering::AcqRel);
            self.delay_owners.fetch_add(1, Ordering::AcqRel);
            return self.generation();
        }
        let generation = self
            .generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        if let Ok(mut events) = self.events.lock() {
            events.clear();
            self.buffered_press.store(false, Ordering::Release);
            self.overflowed.store(false, Ordering::Release);
            self.expired.store(false, Ordering::Release);
            self.abort_requested.store(false, Ordering::Release);
            self.message_posted.store(false, Ordering::Release);
            self.pending_len.store(0, Ordering::Release);
            self.completion.store(0, Ordering::Release);
            self.deadline_ms
                .store(crate::now_ms().saturating_add(duration_ms.max(1)), Ordering::Release);
            self.owners.store(1, Ordering::Release);
            self.delay_owners.store(1, Ordering::Release);
            self.accept_owners.store(0, Ordering::Release);
            self.active.store(true, Ordering::Release);
        }
        generation
    }

    pub fn begin_accept_hold(&self) -> u64 {
        self.acceptance.fetch_add(1, Ordering::AcqRel);
        if self.active.load(Ordering::Acquire) {
            self.owners.fetch_add(1, Ordering::AcqRel);
            self.accept_owners.fetch_add(1, Ordering::AcqRel);
            self.deadline_ms
                .fetch_min(crate::now_ms().saturating_add(1_500), Ordering::AcqRel);
            return self.generation();
        }
        let generation = self.generation.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        if let Ok(mut events) = self.events.lock() {
            events.clear();
            self.buffered_press.store(false, Ordering::Release);
            self.overflowed.store(false, Ordering::Release);
            self.expired.store(false, Ordering::Release);
            self.abort_requested.store(false, Ordering::Release);
            self.message_posted.store(false, Ordering::Release);
            self.pending_len.store(0, Ordering::Release);
            self.completion.store(0, Ordering::Release);
            self.deadline_ms.store(crate::now_ms().saturating_add(1_500), Ordering::Release);
            self.owners.store(1, Ordering::Release);
            self.delay_owners.store(0, Ordering::Release);
            self.accept_owners.store(1, Ordering::Release);
            self.active.store(true, Ordering::Release);
        }
        generation
    }

    pub fn accept_lease(&self) -> crate::AcceptLease {
        crate::AcceptLease { generation: self.generation(), acceptance: self.acceptance.load(Ordering::Acquire),
            deadline_ms: self.deadline_ms.load(Ordering::Acquire) }
    }

    pub fn owns_accept(&self, lease: crate::AcceptLease) -> bool {
        self.active.load(Ordering::Acquire) && self.accept_lease() == lease
            && self.accept_owners.load(Ordering::Acquire) != 0
    }

    pub fn can_commit_accept(&self, lease: crate::AcceptLease, cancelled: bool, now: u64) -> bool {
        !cancelled && self.owns_accept(lease) && now < lease.deadline_ms
            && !self.abort_requested.load(Ordering::Acquire)
    }

    pub fn release_accept_lease(&self, lease: crate::AcceptLease) -> bool {
        self.owns_accept(lease) && self.release_accept_owner()
    }

    /// Releases one nested delay owner. Only the last owner may replay and close capture.
    pub fn release_owner(&self) -> bool {
        let released = self.delay_owners
            .try_update(Ordering::AcqRel, Ordering::Acquire, |owners| {
                owners.checked_sub(1)
            });
        if released.is_err() { return false; }
        self.release_total_owner()
    }

    pub fn release_accept_owner(&self) -> bool {
        let released = self.accept_owners
            .try_update(Ordering::AcqRel, Ordering::Acquire, |owners| owners.checked_sub(1));
        if released.is_err() { return false; }
        self.release_total_owner()
    }

    #[cfg(test)]
    pub(crate) fn has_accept_owner(&self) -> bool {
        self.accept_owners.load(Ordering::Acquire) != 0
    }

    fn release_total_owner(&self) -> bool {
        self.owners
            .try_update(Ordering::AcqRel, Ordering::Acquire, |owners| owners.checked_sub(1))
            .is_ok_and(|previous| previous == 1)
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    #[cfg(windows)]
    pub fn timer_interval_ms(&self) -> u32 {
        self.deadline_ms
            .load(Ordering::Acquire)
            .saturating_sub(crate::now_ms())
            .clamp(1, 30_000) as u32
    }

    #[cfg(windows)]
    pub fn set_timer_id(&self, generation: u64, timer_id: usize) {
        self.timer_generation.store(generation, Ordering::Release);
        self.timer_id.store(timer_id, Ordering::Release);
    }

    #[cfg(windows)]
    pub fn take_timer_generation(&self, timer_id: usize) -> Option<u64> {
        if self
            .timer_id
            .compare_exchange(timer_id, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            Some(self.timer_generation.load(Ordering::Acquire))
        } else {
            None
        }
    }

    #[cfg(windows)]
    pub fn take_timer_id(&self, generation: u64) -> Option<usize> {
        if self.timer_generation.load(Ordering::Acquire) == generation {
            let id = self.timer_id.swap(0, Ordering::AcqRel);
            (id != 0).then_some(id)
        } else {
            None
        }
    }

    pub fn expire(&self, generation: u64) -> bool {
        if self.generation() != generation || !self.active.load(Ordering::Acquire) {
            return false;
        }
        self.expired.store(true, Ordering::Release);
        self.abort_requested.store(true, Ordering::Release);
        true
    }

    /// Returns true when the hook must swallow this event. A true return with `abort` set
    /// means the hook thread must immediately finish and replay the complete buffer.
    pub fn record(&self, key: BufferedKey) -> bool {
        self.record_at(key, crate::now_ms())
    }

    pub(crate) fn record_at(&self, key: BufferedKey, now_ms: u64) -> bool {
        self.writers.fetch_add(1, Ordering::AcqRel);
        if !self.active.load(Ordering::Acquire) {
            self.writers.fetch_sub(1, Ordering::Release);
            return false;
        }
        if self.abort_requested.load(Ordering::Acquire) {
            self.queue_pending(key);
            self.writers.fetch_sub(1, Ordering::Release);
            return true;
        }
        let encoded = (1u64 << 32)
            | (u64::from(key.scan) << 2)
            | (u64::from(key.numpad.unwrap_or(0)) << 33)
            | (u64::from(key.down) << 1)
            | u64::from(key.extended);
        let mut events = match self.events.try_lock() {
            Ok(events) => events,
            Err(_) => {
                if !self.active.load(Ordering::Acquire) {
                    self.writers.fetch_sub(1, Ordering::Release);
                    return false;
                }
                self.overflowed.store(true, Ordering::Release);
                self.abort_requested.store(true, Ordering::Release);
                self.queue_pending_encoded(encoded);
                self.writers.fetch_sub(1, Ordering::Release);
                return true;
            }
        };
        events.push(key);
        if key.down { self.buffered_press.store(true, Ordering::Release); }
        let expired = now_ms >= self.deadline_ms.load(Ordering::Acquire);
        let overflowed = events.len() > 512;
        if expired {
            self.expired.store(true, Ordering::Release);
        }
        if overflowed {
            self.overflowed.store(true, Ordering::Release);
        }
        if expired || overflowed {
            self.abort_requested.store(true, Ordering::Release);
        }
        self.writers.fetch_sub(1, Ordering::Release);
        true
    }

    fn queue_pending(&self, key: BufferedKey) {
        let encoded = (1u64 << 32)
            | (u64::from(key.scan) << 2)
            | (u64::from(key.numpad.unwrap_or(0)) << 33)
            | (u64::from(key.down) << 1)
            | u64::from(key.extended);
        self.queue_pending_encoded(encoded);
    }

    fn queue_pending_encoded(&self, encoded: u64) {
        let index = self.pending_len.fetch_add(1, Ordering::AcqRel);
        if let Some(slot) = self.pending.get(index) {
            slot.store(encoded, Ordering::Release);
        } else {
            self.overflowed.store(true, Ordering::Release);
        }
    }

    #[cfg(test)]
    pub(crate) fn set_deadline_for_test(&self, deadline_ms: u64) {
        self.deadline_ms.store(deadline_ms, Ordering::Release);
    }

    pub fn take_abort_request(&self) -> bool {
        self.abort_requested.load(Ordering::Acquire)
            && !self.message_posted.swap(true, Ordering::AcqRel)
    }

    pub(crate) fn request_replay(&self) -> u64 {
        self.replay_requested.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub(crate) fn complete_replay(&self, request: u64) {
        self.replay_completed.fetch_max(request, Ordering::AcqRel);
    }

    pub(crate) fn replay_completed(&self, request: u64) -> bool {
        self.replay_completed.load(Ordering::Acquire) >= request
    }

    #[cfg(windows)]
    pub fn auto_completion(&self) -> u64 {
        self.completion.load(Ordering::Acquire)
    }

    #[cfg(windows)]
    pub fn abort_reason(&self) -> Option<bool> {
        self.abort_requested
            .load(Ordering::Acquire)
            .then(|| self.expired.load(Ordering::Acquire))
    }

    #[cfg(windows)]
    pub fn mark_auto_completion(&self, result: u64) {
        self.completion.store(result, Ordering::Release);
    }

    pub fn finish(&self) -> (Vec<BufferedKey>, bool, bool) {
        self.owners.store(0, Ordering::Release);
        self.delay_owners.store(0, Ordering::Release);
        self.accept_owners.store(0, Ordering::Release);
        self.active.store(false, Ordering::Release);
        while self.writers.load(Ordering::Acquire) != 0 {
            std::thread::yield_now();
        }
        let Ok(mut events) = self.events.lock() else {
            return (Vec::new(), true, false);
        };
        let keys = self.drain_buffered(&mut events);
        let overflowed = self.overflowed.swap(false, Ordering::AcqRel);
        let expired = self.expired.swap(false, Ordering::AcqRel);
        (keys, overflowed, expired)
    }

    /// An empty queue (or only releases) needs no round trip before drawing.
    #[cfg(windows)]
    pub(crate) fn has_buffered_press(&self) -> bool {
        self.buffered_press.load(Ordering::Acquire)
    }

    /// Runs on the hook thread while the current acceptance exclusively owns capture.
    /// Only the acceptance ID changes, leaving capture and its original deadline active.
    pub(crate) fn transfer_accept_to_head<T>(&self, lease: crate::AcceptLease, now: u64,
        select: impl FnOnce(&[BufferedKey]) -> Option<(usize, T)>) -> Option<(crate::AcceptLease, T)> {
        if !self.can_commit_accept(lease, false, now) || self.owners.load(Ordering::Acquire) != 1
            || self.pending_len.load(Ordering::Acquire) != 0
        {
            return None;
        }
        let mut events = self.events.try_lock().ok()?;
        let (count, next) = select(&events)?;
        events.drain(..count);
        self.buffered_press.store(events.iter().any(|key| key.down), Ordering::Release);
        self.acceptance.fetch_add(1, Ordering::AcqRel);
        Some((self.accept_lease(), next))
    }

    #[cfg(any(windows, test))]
    pub(crate) fn requeue_transferred_press(&self, key: BufferedKey) {
        let mut events = self.events.lock().unwrap_or_else(|error| error.into_inner());
        events.insert(0, key);
        self.buffered_press.store(true, Ordering::Release);
    }

    /// Extract a replay batch while continuing to capture physical events. Replay runs on the
    /// hook thread, so events that arrive during SendInput are appended for the next batch.
    pub fn take_replay_batch(&self) -> Vec<BufferedKey> {
        let Ok(mut events) = self.events.lock() else {
            return Vec::new();
        };
        self.drain_buffered(&mut events)
    }

    /// Close capture only after the current replay batch was sent. Events already in flight are
    /// collected and returned as another batch; an empty result means capture is now closed.
    pub fn finish_replay_batch(&self) -> Option<Vec<BufferedKey>> {
        self.active.store(false, Ordering::Release);
        while self.writers.load(Ordering::Acquire) != 0 {
            std::thread::yield_now();
        }
        let Ok(mut events) = self.events.lock() else {
            self.active.store(true, Ordering::Release);
            return Some(Vec::new());
        };
        let buffered = self.drain_buffered(&mut events);
        if buffered.is_empty() {
            None
        } else {
            self.active.store(true, Ordering::Release);
            Some(buffered)
        }
    }

    /// Shared driver used by the hook message pump and deterministic queue regressions.
    /// Decide each event once. A new acceptance owns the remaining tail until its insertion
    /// finishes; the releasing caller can return as soon as that ownership transfer happens.
    pub(crate) fn replay(&self, mut send: impl FnMut(&[BufferedKey], bool) -> bool) -> ReplayResult {
        let mut send_failed = false;
        let mut buffered = self.take_replay_batch();
        loop {
            let mut next = 0;
            loop {
                if crate::now_ms() >= self.deadline_ms.load(Ordering::Acquire) {
                    self.expire(self.generation());
                }
                let abort = self.abort_requested.load(Ordering::Acquire);
                if !abort && self.owners.load(Ordering::Acquire) != 0 {
                    // Physical input arriving during replay is already in events. The original
                    // batch's unsent suffix must stay ahead of it.
                    let mut events = self.events.lock().unwrap_or_else(|p| p.into_inner());
                    events.splice(0..0, buffered[next..].iter().copied());
                    self.buffered_press.store(events.iter().any(|key| key.down), Ordering::Release);
                    return ReplayResult::Paused { send_failed };
                }
                let Some(event) = buffered.get(next) else { break };
                send_failed |= !send(std::slice::from_ref(event), abort);
                next += 1;
            }
            match self.finish_replay_batch() {
                Some(next) => buffered = next,
                None => break,
            }
        }
        let (_, overflowed, expired) = self.finish();
        ReplayResult::Finished { send_failed, overflowed, expired }
    }

    fn drain_buffered(&self, events: &mut Vec<BufferedKey>) -> Vec<BufferedKey> {
        let mut keys = std::mem::take(events);
        self.buffered_press.store(false, Ordering::Release);
        let pending_len = self
            .pending_len
            .swap(0, Ordering::AcqRel)
            .min(self.pending.len());
        for pending in self.pending.iter().take(pending_len) {
            let encoded = pending.swap(0, Ordering::AcqRel);
            if encoded >> 32 != 0 {
                keys.push(BufferedKey {
                    scan: ((encoded >> 2) & 0xffff) as u16,
                    down: encoded & 2 != 0,
                    numpad: ((encoded >> 33) as u8 != 0).then_some((encoded >> 33) as u8),
                    extended: encoded & 1 != 0,
                    replay: None,
                });
            }
        }
        keys
    }
}

#[cfg(any(windows, test))]
pub(crate) fn begin_accept_hold_for_decision(
    state: &KeyboardDelayState,
    decision: &Decision,
) -> Option<u64> {
    matches!(
        decision,
        Decision::Swallow(Some(Command::AcceptWord { .. } | Command::AcceptAll { .. } | Command::Pick { .. }
            | Command::RecheckRewrite { .. } | Command::AwaitHint { .. }))
    )
    .then(|| state.begin_accept_hold())
}

/// The hook's return decision and the runtime's acknowledged opening share one CAS.
/// A reply that timed out cannot consume a key, even if its hook claim ran later.
#[cfg(any(windows, test))]
pub(crate) fn settle_shortcut_claim(claim: &crate::AcceptCancellation) -> bool {
    claim.cancel_before_mutation();
    claim.mutation_started()
}

#[cfg(any(windows, test))]
pub(crate) fn same_deferred_rewrite_source(
    captured: &crate::Target, verified: Option<&crate::Target>, invalidated: bool,
) -> bool {
    !invalidated && !captured.element_id.is_empty() && verified == Some(captured)
}

#[cfg(any(windows, test))]
pub(crate) fn rewrite_focus_unchanged(
    same_element: bool, original: ReplayTarget, current: Option<ReplayTarget>, epoch: u64, current_epoch: u64,
) -> bool {
    same_element && current == Some(original) && current_epoch == epoch
}

#[cfg(test)]
#[test]
fn retained_runtime_id_is_insufficient_without_a_current_element_and_focus_epoch() {
    let native = ReplayTarget { foreground: 1, focus: 2, pid: 3 };
    assert!(rewrite_focus_unchanged(true, native, Some(native), 7, 7));
    assert!(!rewrite_focus_unchanged(false, native, Some(native), 7, 7));
    assert!(!rewrite_focus_unchanged(true, native, Some(native), 7, 8));
    assert!(!rewrite_focus_unchanged(true, native, None, 7, 7));
}

#[cfg(any(windows, test))]
pub(crate) fn consume_deferred_rewrite_transition(
    held: &mut Option<(u16, u64)>, scan: u16, down: bool, now: u64,
) -> bool {
    let Some((original, last_down)) = held.as_mut() else { return false; };
    if scan != *original { return false; }
    if !down {
        *held = None;
        return true;
    }
    if now.saturating_sub(*last_down) > writepilot_core::keys::HELD_LOST_MS {
        *held = None;
        return false;
    }
    *last_down = now;
    true
}

#[cfg(test)]
#[test]
fn only_the_original_rewrite_press_owns_its_repeats_and_release() {
    let scan = 0x2e; // A custom binding uses a scan other than D.
    let mut held = Some((scan, 1));
    assert!(!consume_deferred_rewrite_transition(&mut held, 0x1d, false, 2));
    assert!(consume_deferred_rewrite_transition(&mut held, scan, true, 3));
    assert!(!consume_deferred_rewrite_transition(&mut held, 0x20, true, 4));
    assert!(consume_deferred_rewrite_transition(&mut held, scan, false, 5));
    assert!(!consume_deferred_rewrite_transition(&mut held, scan, true, 6));
    held = Some((scan, 1));
    assert!(!consume_deferred_rewrite_transition(&mut held, scan, true,
        2 + writepilot_core::keys::HELD_LOST_MS));
    assert!(held.is_none());
}

#[cfg(test)]
#[test]
fn a_deferred_rewrite_permit_requires_the_exact_virtual_editor_and_no_invalidation() {
    let original = crate::Target { foreground: 1, focus: 2, pid: 3, element_id: vec![4, 1] };
    let other_editor = crate::Target { element_id: vec![4, 2], ..original.clone() };
    let unknown = crate::Target { element_id: Vec::new(), ..original.clone() };
    assert!(same_deferred_rewrite_source(&original, Some(&original), false));
    assert!(!same_deferred_rewrite_source(&original, Some(&other_editor), false));
    assert!(!same_deferred_rewrite_source(&original, Some(&original), true));
    assert!(!same_deferred_rewrite_source(&original, None, false));
    assert!(!same_deferred_rewrite_source(&unknown, Some(&unknown), false));
}

#[cfg(any(windows, test))]
pub(crate) fn shortcut_return_modifiers(requested: Mods, held: Mods) -> Option<Mods> {
    if (held.ctrl && !requested.ctrl) || (held.alt && !requested.alt)
        || (held.shift && !requested.shift) || (held.win && !requested.win)
    {
        return None;
    }
    Some(Mods {
        ctrl: requested.ctrl && !held.ctrl,
        alt: requested.alt && !held.alt,
        shift: requested.shift && !held.shift,
        win: requested.win && !held.win,
    })
}

#[cfg(test)]
#[test]
fn returning_a_shortcut_does_not_release_control_for_the_following_buffered_key() {
    use writepilot_core::keys::{CTRL, NO_MODS};
    assert_eq!(shortcut_return_modifiers(CTRL, CTRL), Some(NO_MODS));
    assert_eq!(shortcut_return_modifiers(CTRL, NO_MODS), Some(CTRL));
    assert_eq!(shortcut_return_modifiers(CTRL, Mods { alt: true, ..CTRL }), None,
        "independent modifier presses cannot turn a returned Ctrl+D into Ctrl+Alt+D");
}

impl TargetIdentity {
    pub fn matches_window_process(&self, current: &TargetIdentity) -> bool {
        self.foreground == current.foreground
            && self.focus == current.focus
            && self.pid == current.pid
    }

    pub fn matches(&self, current: &TargetIdentity) -> bool {
        self.foreground == current.foreground
            && self.focus == current.focus
            && self.pid == current.pid
            && !self.element_id.is_empty()
            && self.element_id == current.element_id
    }

    /// Match the stable target identity while allowing Chromium's UIA element HWND
    /// to be absent or represented by a child/ancestor HWND in the same window tree.
    pub fn matches_in_window_tree(
        &self,
        current: &TargetIdentity,
        element_window: ElementWindowRelation,
    ) -> bool {
        self.foreground == current.foreground
            && self.focus == current.focus
            && self.pid == current.pid
            && !self.element_id.is_empty()
            && self.element_id == current.element_id
            && matches!(
                element_window,
                ElementWindowRelation::Unspecified
                    | ElementWindowRelation::Same
                    | ElementWindowRelation::AncestorOrDescendant
            )
    }
}

#[cfg(test)]
mod delay_tests {
    use super::{begin_accept_hold_for_decision, BufferedKey, KeyboardDelayState};

    fn key(scan: u16, down: bool) -> BufferedKey {
        BufferedKey { scan, down, numpad: None, extended: false, replay: None }
    }

    #[test]
    fn replay_driver_yields_to_second_acceptance_without_resending_its_suffix() {
        use super::ReplayResult;
        let state = KeyboardDelayState::default();
        state.begin_accept_hold();
        let keys = [key(0x0f, true), key(0x0f, false), key(0x39, true), key(0x39, false)];
        for event in keys { state.record_at(event, 100); }
        assert!(state.release_accept_owner());
        let mut callbacks = 0;
        let result = state.replay(|batch, _| {
            callbacks += 1;
            assert!(callbacks <= keys.len(), "replay spins on the next acceptance's suffix instead of yielding to runtime");
            for event in batch {
                if state.has_accept_owner() { state.record_at(*event, 100); }
                else if event.down && event.scan == 0x0f { state.begin_accept_hold(); }
            }
            true
        });
        assert_eq!(result, ReplayResult::Paused { send_failed: false });
        assert!(state.release_accept_owner());
        let mut delivered = Vec::new();
        assert_eq!(state.replay(|batch, _| { delivered.extend_from_slice(batch); true }),
            ReplayResult::Finished { send_failed: false, overflowed: false, expired: false });
        assert_eq!(delivered, keys[1..]);
    }

    #[test]
    fn delayed_tab_uses_fresh_physical_press_after_a_slow_paste() {
        use super::{decide_replayed_key, ReplayStamp, ReplayTarget};
        use writepilot_core::keys::{Command, Decision, KeyEvent, KeyGate, KeySnapshot, Offered, NO_MODS, SCAN_TAB};
        let target = ReplayTarget { foreground: 1, focus: 2, pid: 3 };
        let mut gate = KeyGate::default();
        gate.publish(KeySnapshot { valid_until: 350, offered: Some(Offered {
            lineage: 7, start: 4, words: vec![(8, false)], end: 8, esc: true,
        }), ..KeySnapshot::default() });
        let event = KeyEvent { scan: SCAN_TAB, down: true, numpad: None, mods: NO_MODS, own: false };
        let stamp = ReplayStamp { at_ms: 100, valid_until: 350, lineage: Some(7), shown_end: Some(18), target };
        assert_eq!(decide_replayed_key(&mut gate, event, Some(stamp), Some(target), 700),
            Decision::Swallow(Some(Command::AcceptWord { lineage: 7, from: 4, to: 8, space: false })));
    }

    #[test]
    fn replayed_tab_requires_the_current_remainders_receipt_at_decision_time() {
        use super::{decide_replayed_key_with_visibility, ReplayStamp, ReplayTarget};
        use writepilot_core::keys::{Command, Decision, KeyEvent, KeyGate, KeySnapshot, Offered, PresentationVisibility, NO_MODS, SCAN_TAB};
        let target = ReplayTarget { foreground: 1, focus: 2, pid: 3 };
        for visible in [false, true] {
            let mut gate = KeyGate::default();
            gate.publish(KeySnapshot { valid_until: 350, offered: Some(Offered {
                lineage: 7, start: 4, words: vec![(8, false)], end: 8, esc: true,
            }), ..KeySnapshot::default() });
            let event = KeyEvent { scan: SCAN_TAB, down: true, numpad: None, mods: NO_MODS, own: false };
            let stamp = ReplayStamp { at_ms: 100, valid_until: 350, lineage: Some(7), shown_end: Some(18), target };
            let visibility = if visible { PresentationVisibility::ALL } else { PresentationVisibility::NONE };
            let decision = decide_replayed_key_with_visibility(&mut gate, event, Some(stamp), Some(target), 700, visibility);
            if visible { assert!(matches!(decision, Decision::Swallow(Some(Command::AcceptWord { from: 4, to: 8, .. })))); }
            else { assert_eq!(decision, Decision::Pass); }
        }
    }

    #[test]
    fn tab_captured_after_pending_acceptance_publish_keeps_the_visible_offer_origin() {
        use super::{acceptance_replay_origin, capture_replay_stamp, decide_replayed_key_with_visibility, ReplayTarget};
        use writepilot_core::keys::{Command, Decision, KeyEvent, KeyGate, KeySnapshot, Offered, PresentationVisibility, NO_MODS, SCAN_TAB};
        let target = ReplayTarget { foreground: 1, focus: 2, pid: 3 };
        let mut gate = KeyGate::default();
        let original = KeySnapshot { valid_until: 350, offered: Some(Offered {
            lineage: 7, start: 0, words: vec![(4, false), (8, false)], end: 8, esc: true,
        }), ..KeySnapshot::default() };
        gate.publish(original.clone());
        let down = KeyEvent { scan: SCAN_TAB, down: true, numpad: None, mods: NO_MODS, own: false };
        let accepted = gate.decide_with_visibility(down, 50, PresentationVisibility::ALL);
        assert!(matches!(accepted,
            Decision::Swallow(Some(Command::AcceptWord { from: 0, to: 4, .. }))));
        let origin = acceptance_replay_origin(gate.snapshot(), &accepted, 50, Some(target), Some(usize::MAX));
        // The runtime withdraws the offer while the first insertion is in flight.
        gate.publish(KeySnapshot { offered: None, ..original.clone() });
        let captured_up = capture_replay_stamp(gate.snapshot(), 80, target, Some(usize::MAX), origin, Some(target));
        let captured_down = capture_replay_stamp(gate.snapshot(), 100, target, Some(usize::MAX), origin, Some(target));
        // A ready remainder can be drawn after the last source snapshot expired.
        gate.publish(KeySnapshot { offered: Some(Offered { start: 4, words: vec![(8, false)],
            ..original.offered.clone().unwrap() }), ..original });
        assert_eq!(decide_replayed_key_with_visibility(&mut gate, KeyEvent { down: false, ..down },
            Some(captured_up), Some(target), 700, PresentationVisibility::ALL), Decision::Swallow(None));
        assert_eq!(decide_replayed_key_with_visibility(&mut gate, down,
            Some(captured_down), Some(target), 700, PresentationVisibility::ALL),
            Decision::Swallow(Some(Command::AcceptWord { lineage: 7, from: 4, to: 8, space: false })));
    }

    #[test]
    fn pending_acceptance_origin_never_bypasses_freshness_target_or_receipt_guards() {
        use super::{acceptance_replay_origin, capture_replay_stamp, decide_replayed_key_with_visibility, ReplayTarget};
        use writepilot_core::keys::{Decision, KeyEvent, KeyGate, KeySnapshot, Offered, PresentationVisibility, NO_MODS, SCAN_TAB};
        let target = ReplayTarget { foreground: 1, focus: 2, pid: 3 };
        for (name, at_ms, capture_target, replay_target, lineage, visible, cancelled, edited) in [
            ("stale physical press", 350, Some(target), Some(target), 7, true, false, false),
            ("capture in another focus", 100, Some(ReplayTarget { focus: 9, ..target }), Some(target), 7, true, false, false),
            ("capture in another window", 100, Some(ReplayTarget { foreground: 9, ..target }), Some(target), 7, true, false, false),
            ("capture in another process", 100, Some(ReplayTarget { pid: 9, ..target }), Some(target), 7, true, false, false),
            ("missing capture target", 100, None, Some(target), 7, true, false, false),
            ("replay in another focus", 100, Some(target), Some(ReplayTarget { focus: 9, ..target }), 7, true, false, false),
            ("different suggestion", 100, Some(target), Some(target), 8, true, false, false),
            ("pending or failed receipt", 100, Some(target), Some(target), 7, false, false, false),
            ("cancelled acceptance", 100, Some(target), Some(target), 7, true, true, false),
            ("intervening text input", 100, Some(target), Some(target), 7, true, false, true),
        ] {
            let mut gate = KeyGate::default();
            gate.publish(KeySnapshot { valid_until: 350, offered: Some(Offered {
                lineage: 7, start: 0, words: vec![(4, false), (8, false)], end: 8, esc: true,
            }), ..KeySnapshot::default() });
            let down = KeyEvent { scan: SCAN_TAB, down: true, numpad: None, mods: NO_MODS, own: false };
            let accepted = gate.decide_with_visibility(down, 50, PresentationVisibility::ALL);
            let origin = acceptance_replay_origin(gate.snapshot(), &accepted, 50, Some(target), Some(usize::MAX));
            assert!(origin.is_some(), "{name}");
            gate.decide(KeyEvent { down: false, ..down }, 60);
            // The pending snapshot can have no freshness of its own at all.
            gate.publish(KeySnapshot::default());
            let stamp = capture_replay_stamp(gate.snapshot(), at_ms, target, Some(usize::MAX),
                if cancelled { None } else { origin }, capture_target);
            gate.publish(KeySnapshot { valid_until: 350, offered: Some(Offered {
                lineage, start: 4, words: vec![(8, false)], end: 8, esc: true,
            }), ..KeySnapshot::default() });
            if edited { gate.text_passed(); }
            let visibility = if visible { PresentationVisibility::ALL } else { PresentationVisibility::NONE };
            assert_eq!(decide_replayed_key_with_visibility(&mut gate, down, Some(stamp), replay_target, 700, visibility),
                Decision::Pass, "{name}");
        }
    }

    #[test]
    fn three_tabs_then_space_complete_in_order_across_slow_insertions() {
        use super::{acceptance_replay_origin, capture_replay_stamp, decide_replayed_key, ReplayResult, ReplayTarget};
        use writepilot_core::keys::{Command, Decision, KeyEvent, KeyGate, KeySnapshot, Offered, NO_MODS, SCAN_TAB};
        let state = KeyboardDelayState::default();
        let target = ReplayTarget { foreground: 1, focus: 2, pid: 3 };
        let mut gate = KeyGate::default();
        let original = KeySnapshot { valid_until: 350, offered: Some(Offered {
            lineage: 7, start: 0, words: vec![(4, false), (8, false), (12, false)], end: 12, esc: true,
        }), ..KeySnapshot::default() };
        gate.publish(original.clone());
        let down = KeyEvent { scan: SCAN_TAB, down: true, numpad: None, mods: NO_MODS, own: false };
        let accepted = gate.decide(down, 1);
        assert!(begin_accept_hold_for_decision(&state, &accepted).is_some());
        let origin = acceptance_replay_origin(gate.snapshot(), &accepted, 1, Some(target), Some(usize::MAX));
        gate.publish(KeySnapshot { offered: None, ..original.clone() });
        let keys = [key(0x0f, false), key(0x0f, true), key(0x0f, false),
            key(0x0f, true), key(0x0f, false), key(0x39, true), key(0x39, false)];
        for mut event in keys {
            event.replay = Some(capture_replay_stamp(gate.snapshot(), 100, target, Some(usize::MAX), origin, Some(target)));
            state.record_at(event, 100);
        }
        let mut trace = Vec::new();
        for word in 1..=3 {
            trace.push(format!("insert:{word}"));
            gate.publish(KeySnapshot { offered: original.offered.clone().filter(|_| word < 3)
                .map(|offer| Offered { start: 4 * word as usize, ..offer }), ..original.clone() });
            assert!(state.release_accept_owner());
            let request = state.request_replay();
            assert!(!state.replay_completed(request), "a previous pass must not acknowledge this one");
            let result = state.replay(|batch, abort| {
                assert!(!abort);
                for event in batch {
                    let decision = decide_replayed_key(&mut gate, KeyEvent { scan: event.scan,
                        down: event.down, ..down }, event.replay, Some(target), 400 * word);
                    match decision {
                        Decision::Swallow(Some(command @ Command::AcceptWord { .. })) => {
                            assert!(begin_accept_hold_for_decision(&state, &Decision::Swallow(Some(command))).is_some());
                            gate.publish(KeySnapshot { offered: None, ..original.clone() });
                        }
                        Decision::Swallow(None) => {}
                        Decision::Pass => trace.push(format!("key:{:x}:{}", event.scan, event.down)),
                        other => panic!("unexpected {other:?}"),
                    }
                }
                true
            });
            state.complete_replay(request);
            assert!(state.replay_completed(request));
            assert_eq!(result, if word < 3 { ReplayResult::Paused { send_failed: false } }
                else { ReplayResult::Finished { send_failed: false, overflowed: false, expired: false } });
        }
        assert_eq!(trace, ["insert:1", "insert:2", "insert:3", "key:39:true", "key:39:false"]);
        assert!(!state.active.load(std::sync::atomic::Ordering::Acquire));
    }

    #[test]
    fn replay_pause_keeps_original_tail_before_new_physical_input() {
        use super::ReplayResult;
        let state = KeyboardDelayState::default();
        state.begin_accept_hold();
        let tab = key(0x0f, true);
        let space = key(0x39, true);
        let letter = key(0x1e, true);
        state.record_at(tab, 100);
        state.record_at(space, 100);
        assert!(state.release_accept_owner());
        assert_eq!(state.replay(|batch, _| {
            assert_eq!(batch, [tab]);
            state.begin_accept_hold();
            state.record_at(letter, 200);
            true
        }), ReplayResult::Paused { send_failed: false });
        assert!(state.release_accept_owner());
        let mut passed = Vec::new();
        state.replay(|batch, _| { passed.extend_from_slice(batch); true });
        assert_eq!(passed, [space, letter]);
    }

    #[test]
    fn changed_focus_offer_and_stale_physical_press_never_reuse_old_freshness() {
        use super::{decide_replayed_key, ReplayStamp, ReplayTarget};
        use writepilot_core::keys::{Decision, KeyEvent, KeyGate, KeySnapshot, Offered, NO_MODS, SCAN_TAB};
        let target = ReplayTarget { foreground: 1, focus: 2, pid: 3 };
        let stamp = ReplayStamp { at_ms: 100, valid_until: 350, lineage: Some(7), shown_end: Some(18), target };
        let event = KeyEvent { scan: SCAN_TAB, down: true, numpad: None, mods: NO_MODS, own: false };
        for (lineage, captured, current_target) in [
            (7, stamp, Some(ReplayTarget { focus: 9, ..target })),
            (7, stamp, Some(ReplayTarget { foreground: 9, ..target })),
            (7, stamp, Some(ReplayTarget { pid: 9, ..target })),
            (7, stamp, None),
            (8, stamp, Some(target)),
            (7, ReplayStamp { at_ms: 400, ..stamp }, Some(target)),
        ] {
            let mut gate = KeyGate::default();
            gate.publish(KeySnapshot {
                // Focus failure must pass even when the current snapshot has not timed out.
                valid_until: if current_target != Some(target) { 1_000 } else { 350 },
                offered: Some(Offered {
                    lineage, start: 4, words: vec![(8, false)], end: 8, esc: true,
                }), ..KeySnapshot::default()
            });
            assert_eq!(decide_replayed_key(&mut gate, event, Some(captured), current_target, 700), Decision::Pass);
        }
        let mut gate = KeyGate::default(); // cancellation published no offer
        assert_eq!(decide_replayed_key(&mut gate, event, Some(stamp), Some(target), 700), Decision::Pass);
        gate.publish(KeySnapshot { valid_until: 350, offered: Some(Offered {
            lineage: 7, start: 4, words: vec![(8, false)], end: 8, esc: true,
        }), ..KeySnapshot::default() });
        gate.text_passed(); // a prior replayed letter already invalidated the snapshot
        assert_eq!(decide_replayed_key(&mut gate, event, Some(stamp), Some(target), 700), Decision::Pass);
    }

    #[test]
    fn replay_checks_the_deadline_between_events_without_waiting_for_the_timer_message() {
        use super::ReplayResult;
        let state = KeyboardDelayState::default();
        state.begin_accept_hold();
        let keys = [key(0x1e, true), key(0x1e, false), key(0x0f, true)];
        for event in keys { state.record_at(event, 100); }
        state.release_accept_owner();
        let mut passed = Vec::new();
        assert_eq!(state.replay(|batch, abort| {
            assert_eq!(abort, !passed.is_empty());
            passed.extend_from_slice(batch);
            state.set_deadline_for_test(0);
            true
        }), ReplayResult::Finished { send_failed: false, overflowed: false, expired: true });
        assert_eq!(passed, keys);
    }

    #[test]
    fn replay_expiry_and_overflow_are_fail_open_even_with_an_acceptance_owner() {
        use super::ReplayResult;
        for overflow in [false, true] {
            let state = KeyboardDelayState::default();
            state.begin_accept_hold();
            if overflow { state.set_deadline_for_test(u64::MAX); }
            else { state.set_deadline_for_test(0); }
            let keys: Vec<_> = (0..if overflow { 513 } else { 4 })
                .map(|i| key(if i % 2 == 0 { 0x0f } else { 0x39 }, i % 2 == 0)).collect();
            for event in &keys { state.record_at(*event, 100); }
            let mut passed = Vec::new();
            assert_eq!(state.replay(|batch, abort| {
                assert!(abort, "no new command may prolong an expired/overflowed queue");
                passed.extend_from_slice(batch);
                true
            }), ReplayResult::Finished { send_failed: false, overflowed: overflow, expired: !overflow });
            assert_eq!(passed, keys);
            assert!(!state.active.load(std::sync::atomic::Ordering::Acquire));
        }
    }

    #[test]
    fn await_hint_starts_an_accept_hold_but_pass_does_not() {
        use writepilot_core::keys::{Chord, Command, Decision, NO_MODS, SCAN_TAB};

        let state = KeyboardDelayState::default();
        let previous_generation = state.generation();
        assert_eq!(begin_accept_hold_for_decision(&state, &Decision::Pass), None);
        assert_eq!(state.generation(), previous_generation);
        assert!(!state.has_accept_owner());

        let decision = Decision::Swallow(Some(Command::AwaitHint { key: Chord::new(SCAN_TAB, NO_MODS) }));
        let generation = begin_accept_hold_for_decision(&state, &decision).expect("AwaitHint must start a hold");
        let lease = state.accept_lease();
        assert_ne!(generation, previous_generation);
        assert_eq!(lease.generation, generation);
        assert!(state.owns_accept(lease));
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum AwaitHintOutcome {
        Returned,
        Dropped,
        Accepted,
    }

    fn replay_after_await_hint(outcome: AwaitHintOutcome, expected: super::ReplayFocus) {
        use super::{AwaitHintReplay, ModifierState, ReplayResult, ReplayTarget,
            capture_replay_stamp, decide_replayed_key, replay_focus};
        use writepilot_core::keys::{Command, Decision, KeyEvent, KeyGate, KeySnapshot, NO_MODS, SCAN_SPACE, SCAN_TAB};

        let state = KeyboardDelayState::default();
        let mut gate = KeyGate::default();
        gate.publish(KeySnapshot { await_hint: true, hint_pending: true, valid_until: 350, ..KeySnapshot::default() });
        let tab = KeyEvent { scan: SCAN_TAB, down: true, numpad: None, mods: NO_MODS, own: false };
        let decision = gate.decide(tab, 1);
        let Decision::Swallow(Some(Command::AwaitHint { key: chord })) = decision else {
            panic!("expected a waiting Tab, got {decision:?}");
        };
        assert!(begin_accept_hold_for_decision(&state, &decision).is_some());
        let lease = state.accept_lease();
        let original_target = ReplayTarget { foreground: 1, focus: 2, pid: 3 };
        let mut replay = AwaitHintReplay::Source(Some(original_target));
        let next_target = match outcome {
            AwaitHintOutcome::Dropped => ReplayTarget { foreground: 5, focus: 6, pid: 7 },
            AwaitHintOutcome::Returned | AwaitHintOutcome::Accepted =>
                ReplayTarget { focus: 4, ..original_target },
        };
        let following = [key(SCAN_SPACE, true), key(SCAN_SPACE, false)];
        for mut event in following {
            event.replay = Some(capture_replay_stamp(
                gate.snapshot(), 50, original_target, None, None, Some(original_target),
            ));
            assert!(state.record_at(event, 50));
        }
        let physical = ModifierState::default();
        gate.publish(KeySnapshot::default());
        let mut delivered = Vec::new();
        if outcome == AwaitHintOutcome::Returned {
            delivered.extend([key(chord.scan, true), key(chord.scan, false)]);
            replay.returned(&mut gate, chord.scan);
        }
        assert!(state.release_accept_lease(lease));
        assert_eq!(state.replay(|batch, abort| {
            assert!(!abort);
            for event in batch {
                let focus = replay_focus(event, Some(next_target), &physical, false, Some(replay));
                let event = BufferedKey { replay: replay.replay_stamp(event.replay), ..*event };
                assert_eq!(focus, expected);
                if focus == super::ReplayFocus::Current
                    && decide_replayed_key(&mut gate, KeyEvent { scan: event.scan, down: event.down, ..tab },
                        event.replay, Some(next_target), 102) == Decision::Pass
                {
                    delivered.push(event);
                }
            }
            true
        }), ReplayResult::Finished { send_failed: false, overflowed: false, expired: false });
        if outcome == AwaitHintOutcome::Returned {
            assert_eq!(delivered, [key(SCAN_TAB, true), key(SCAN_TAB, false), following[0], following[1]]);
        } else {
            assert!(delivered.is_empty());
        }
    }

    #[test]
    fn declined_await_hint_replays_following_keys_at_the_new_focus() {
        replay_after_await_hint(AwaitHintOutcome::Returned, super::ReplayFocus::Current);
    }

    #[test]
    fn dropped_await_hint_suppresses_following_keys_at_the_new_focus() {
        replay_after_await_hint(AwaitHintOutcome::Dropped, super::ReplayFocus::Suppress);
    }

    #[test]
    fn accepted_await_hint_suppresses_following_keys_at_the_new_focus() {
        replay_after_await_hint(AwaitHintOutcome::Accepted, super::ReplayFocus::Suppress);
    }

    #[test]
    fn returned_await_hint_releases_tab_auto_repeat_and_key_up() {
        use super::{AwaitHintReplay, ReplayTarget};
        use writepilot_core::keys::{Command, Decision, KeyEvent, KeyGate, KeySnapshot, NO_MODS, SCAN_TAB};

        let mut gate = KeyGate::default();
        gate.publish(KeySnapshot { await_hint: true, hint_pending: true, valid_until: 350, ..KeySnapshot::default() });
        let tab = KeyEvent { scan: SCAN_TAB, down: true, numpad: None, mods: NO_MODS, own: false };
        assert!(matches!(gate.decide(tab, 1), Decision::Swallow(Some(Command::AwaitHint { .. }))));
        assert_eq!(gate.decide(tab, 50), Decision::Swallow(None));
        gate.publish(KeySnapshot::default());
        let mut replay = AwaitHintReplay::Source(Some(ReplayTarget { foreground: 1, focus: 2, pid: 3 }));
        replay.returned(&mut gate, SCAN_TAB);
        assert_eq!(gate.decide(tab, 100), Decision::Pass, "Tab auto-repeat");
        assert_eq!(gate.decide(KeyEvent { down: false, ..tab }, 101), Decision::Pass, "Tab release");
    }

    #[test]
    fn dropped_await_hint_checks_the_target_of_unstamped_overflow_keys() {
        use super::{AwaitHintReplay, ModifierState, ReplayFocus, ReplayTarget, replay_focus};
        use writepilot_core::keys::SCAN_SPACE;

        let source = ReplayTarget { foreground: 1, focus: 2, pid: 3 };
        let replay = AwaitHintReplay::Source(Some(source));
        let event = key(SCAN_SPACE, true);
        let physical = ModifierState::default();
        assert_eq!(replay_focus(&event, Some(source), &physical, false, Some(replay)), ReplayFocus::Current);
        assert_eq!(replay_focus(&event, Some(ReplayTarget { focus: 4, ..source }), &physical, false, Some(replay)),
            ReplayFocus::Suppress);
    }

    #[test]
    fn literal_tab_space_sequence_replays_space_after_paste_window() {
        use writepilot_core::keys::{Command, Decision};

        let state = KeyboardDelayState::default();
        let decision = Decision::Swallow(Some(Command::AcceptAll {
            lineage: 1,
            from: 0,
            to: 12,
        }));
        assert!(begin_accept_hold_for_decision(&state, &decision).is_some());
        // The user's space at +50 ms is captured while paste_text waits for confirmation at +200 ms.
        assert!(state.record_at(key(0x39, true), 50));
        assert!(state.record_at(key(0x39, false), 50));
        assert!(state.release_accept_owner());
        assert_eq!(state.finish().0, [key(0x39, true), key(0x39, false)]);
    }

    #[test]
    fn two_tabs_are_buffered_and_replayed_in_their_original_order() {
        let state = KeyboardDelayState::default();
        state.begin_for(1_500);
        let tabs = [key(0x0f, true), key(0x0f, false), key(0x0f, true), key(0x0f, false)];
        for event in tabs { assert!(state.record_at(event, 100)); }
        assert_eq!(state.finish().0, tabs);
    }

    #[test]
    fn nested_delay_owner_does_not_close_outer_delay() {
        let state = KeyboardDelayState::default();
        state.begin_for(1_000);
        state.begin_for(300);
        assert!(!state.release_owner());
        assert!(state.active.load(std::sync::atomic::Ordering::Acquire));
        assert!(state.release_owner());
    }

    #[test]
    fn delay_limit_is_capped_at_one_and_a_half_seconds_and_expiry_releases() {
        let state = KeyboardDelayState::default();
        let now = crate::now_ms();
        state.begin_accept_hold();
        let deadline = state.deadline_ms.load(std::sync::atomic::Ordering::Acquire);
        assert!((now + 1_500..=crate::now_ms() + 1_500).contains(&deadline));
        assert!(state.record_at(key(0x39, true), u64::MAX));
        assert!(state.take_abort_request());
        assert_eq!(state.finish().0, [key(0x39, true)]);
    }

    #[test]
    fn ordinary_delay_keeps_requested_duration() {
        let state = KeyboardDelayState::default();
        let now = crate::now_ms();
        state.begin_for(30_000);
        let deadline = state.deadline_ms.load(std::sync::atomic::Ordering::Acquire);
        assert!((now + 30_000..=crate::now_ms() + 30_000).contains(&deadline));
    }

    #[test]
    fn acceptance_also_caps_an_existing_shared_delay_at_one_and_a_half_seconds() {
        use writepilot_core::keys::{Command, Decision};

        let state = KeyboardDelayState::default();
        state.begin_for(30_000);
        let now = crate::now_ms();
        let decision = Decision::Swallow(Some(Command::AcceptAll {
            lineage: 1,
            from: 0,
            to: 12,
        }));
        begin_accept_hold_for_decision(&state, &decision);
        let deadline = state.deadline_ms.load(std::sync::atomic::Ordering::Acquire);
        assert!((now..=crate::now_ms() + 1_500).contains(&deadline));
    }

    #[test]
    fn accepted_tab_activates_hold_before_space_and_runtime_release_replays_it() {
        use writepilot_core::keys::{Command, Decision};

        let state = KeyboardDelayState::default();
        state.begin_for(300);
        let decision = Decision::Swallow(Some(Command::AcceptWord {
            lineage: 1,
            from: 0,
            to: 4,
            space: false,
        }));
        assert!(begin_accept_hold_for_decision(&state, &decision).is_some());
        assert!(state.active.load(std::sync::atomic::Ordering::Acquire));
        assert!(state.record_at(key(0x39, true), 10));
        assert!(!state.release_owner(), "release_keys must not release the acceptance owner");
        assert!(state.active.load(std::sync::atomic::Ordering::Acquire));
        assert!(state.release_accept_owner(), "runtime releases the acceptance owner");
        assert_eq!(state.finish().0, [key(0x39, true)]);
    }

    #[test]
    fn contended_events_are_queued_in_order_without_single_slot_loss() {
        let state = KeyboardDelayState::default();
        state.begin();
        let keys = [
            BufferedKey {
                scan: 0x1E,
                down: true,
                numpad: None,
                extended: false,
                replay: None,
            },
            BufferedKey {
                scan: 0x30,
                down: true,
                numpad: None,
                extended: false,
                replay: None,
            },
            BufferedKey {
                scan: 0x1E,
                down: false,
                numpad: None,
                extended: false,
                replay: None,
            },
        ];
        let lock = state.events.lock().unwrap();
        for event in keys {
            assert!(state.record_at(event, 0));
        }
        drop(lock);
        assert_eq!(state.finish().0, keys);
    }
}

/// Validate a UIA process ID against the process of the focused HWND.
/// UIA providers sometimes report zero, which means the element process is
/// unavailable; in that case the focused window's process is authoritative.
pub fn element_process_matches(expected_pid: u32, focus_pid: u32, element_pid: i32) -> bool {
    focus_pid == expected_pid
        && (element_pid == 0 || (element_pid > 0 && u32::try_from(element_pid) == Ok(expected_pid)))
}

#[cfg(any(windows, test))]
#[derive(Debug)]
pub(crate) struct Watchdog {
    last_tick: u64,
    missed: u8,
}

#[cfg(any(windows, test))]
impl Watchdog {
    const INTERVAL_MS: u64 = 750;

    pub(crate) fn new(now: u64) -> Self {
        Self {
            last_tick: now,
            missed: 0,
        }
    }

    pub(crate) fn tick(&mut self, now: u64, live: bool) -> bool {
        if now.saturating_sub(self.last_tick) < Self::INTERVAL_MS {
            return false;
        }
        self.last_tick = now;
        if live {
            self.missed = 0;
            return false;
        }
        self.missed = self.missed.saturating_add(1);
        if self.missed < 2 {
            return false;
        }
        self.missed = 0;
        true
    }
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WatchdogInterval {
    Callbacks,
    Probe,
    Unavailable,
}

#[cfg(any(windows, test))]
impl WatchdogInterval {
    pub(crate) fn is_live(self, probe_seen: bool) -> bool {
        self == Self::Callbacks || probe_seen
    }
}

#[cfg(any(windows, test))]
pub(crate) fn watchdog_interval(installed: bool, callbacks: u64) -> WatchdogInterval {
    if callbacks != 0 {
        WatchdogInterval::Callbacks
    } else if installed {
        WatchdogInterval::Probe
    } else {
        WatchdogInterval::Unavailable
    }
}

#[cfg(test)]
mod watchdog_tests {
    use super::{Watchdog, WatchdogInterval, capture_repairs, watchdog_interval};

    #[test]
    fn busy_intervals_are_live_without_injecting_a_probe() {
        let interval = watchdog_interval(true, 30);
        assert_eq!(interval, WatchdogInterval::Callbacks);
        assert!(interval.is_live(false));
    }

    #[test]
    fn quiet_intervals_probe_only_when_the_hook_is_marked_installed() {
        let quiet = watchdog_interval(true, 0);
        assert_eq!(quiet, WatchdogInterval::Probe);
        assert!(!quiet.is_live(false));
        assert!(quiet.is_live(true));

        let unavailable = watchdog_interval(false, 0);
        assert_eq!(unavailable, WatchdogInterval::Unavailable);
        assert!(!unavailable.is_live(false));
    }

    #[test]
    fn keyboard_repair_requires_two_misses_since_the_last_callback() {
        let mut watchdog = Watchdog::new(0);
        let quiet = watchdog_interval(true, 0);
        let active = watchdog_interval(true, 1);

        assert_eq!(
            capture_repairs(watchdog.tick(750, quiet.is_live(false)), true, false),
            (false, false)
        );
        assert_eq!(
            capture_repairs(watchdog.tick(1_500, active.is_live(false)), false, false),
            (false, true)
        );
        assert_eq!(
            capture_repairs(watchdog.tick(2_250, quiet.is_live(false)), true, false),
            (false, false)
        );
        assert_eq!(
            capture_repairs(watchdog.tick(3_000, quiet.is_live(false)), true, false),
            (true, false)
        );
    }
}

#[cfg(test)]
mod acceptance_tests {
    use super::*;
    #[test]
    fn stale_acceptance_never_releases_or_commits_the_new_owner() {
        let state = KeyboardDelayState::default();
        state.begin_accept_hold();
        let old = state.accept_lease();
        assert!(state.release_accept_lease(old));
        state.begin_accept_hold();
        let next = state.accept_lease();
        assert_eq!(old.generation, next.generation, "replayed Tabs share the physical queue");
        assert_ne!(old.acceptance, next.acceptance);
        assert!(!state.release_accept_lease(old));
        assert!(!state.can_commit_accept(old, false, 0));
        assert!(state.can_commit_accept(next, false, 0));
        assert!(state.release_accept_lease(next));
    }
    #[test]
    fn deadline_or_cancellation_after_slow_preflight_prevents_commit() {
        let state = KeyboardDelayState::default();
        state.begin_accept_hold();
        let lease = state.accept_lease();
        assert!(!state.can_commit_accept(lease, false, lease.deadline_ms));
        assert!(!state.can_commit_accept(lease, true, 0));
        state.expire(lease.generation);
        assert!(!state.can_commit_accept(lease, false, 0));
    }
}

/// Only direct typing at a verified source-end reservation can retain its tail.
#[cfg(any(windows,test))]
pub(crate) fn retained_reservation_key(vk:u32,mods:writepilot_core::keys::Mods,up:bool)->Option<bool> {
    if mods.ctrl || mods.alt || mods.win {return None;}
    if matches!(vk,0x10|0xa0|0xa1){return Some(false);}
    matches!(vk,0x08|0x20|0x30..=0x39|0x41..=0x5a|0x60..=0x6f|0xba..=0xc0|0xdb..=0xdf|0xe2).then_some(!up)
}

#[cfg(test)]
mod retained_reservation_tests {
    use super::*;
    use writepilot_core::keys::Mods;
    #[test]
    fn only_plain_typing_backspace_and_shift_can_keep_native_lines() {
        let plain=Mods::default();
        for vk in [0x41,0x5a,0x30,0x39,0x20,0x08,0xba,0xde,0xe2,0x60,0x6f] {
            assert_eq!(retained_reservation_key(vk,plain,false),Some(true));
            assert_eq!(retained_reservation_key(vk,plain,true),Some(false));
        }
        for vk in [0x10,0xa0,0xa1] {assert_eq!(retained_reservation_key(vk,plain,false),Some(false));}
        for vk in [0x09,0x0d,0x1b,0x25,0x26,0x27,0x28,0x2e,0x11,0x12,0x5b,0xe5,0xe7,0xff] {
            assert_eq!(retained_reservation_key(vk,plain,false),None);
        }
        for mods in [Mods{ctrl:true,..plain},Mods{alt:true,..plain},Mods{win:true,..plain}] {
            assert_eq!(retained_reservation_key(0x41,mods,false),None);
        }
        assert_eq!(retained_reservation_key(0x41,Mods{shift:true,..plain},false),Some(true));
    }
}

/// Delayed physical scans already classified by the hook. Numpad digits retain
/// their explicit VK-derived `numpad` tag; navigation aliases never gain it.
#[cfg(any(windows,test))]
pub(crate) fn retained_reservation_scan(scan:u16,numpad:Option<u8>,mods:writepilot_core::keys::Mods,down:bool)->Option<bool> {
    if mods.ctrl || mods.alt || mods.win{return None;}
    if matches!(scan,0x2a|0x36){return Some(false);}
    (numpad.is_some() || matches!(scan,0x02..=0x0e|0x10..=0x1b|0x1e..=0x29|0x2b..=0x35|0x37|0x39|0x4a|0x4e|0x56))
        .then_some(down)
}

#[cfg(test)]
mod retained_replay_tests {
    use super::*;
    use writepilot_core::keys::Mods;
    #[test]
    fn delayed_typing_after_acceptance_keeps_the_same_verified_edit_policy() {
        let plain=Mods::default();
        for scan in [0x2d,0x39,0x0e,0x1e,0x10,0x56]{
            assert_eq!(retained_reservation_scan(scan,None,plain,true),Some(true));
            assert_eq!(retained_reservation_scan(scan,None,plain,false),Some(false));
        }
        for scan in [0x01,0x0f,0x1c,0xe01c,0xe04b,0xe04d,0x53,0xe053]{
            assert_eq!(retained_reservation_scan(scan,None,plain,true),None);
        }
        assert_eq!(retained_reservation_scan(0x4f,Some(1),plain,true),Some(true));
        assert_eq!(retained_reservation_scan(0x4f,None,plain,true),None);
        assert_eq!(retained_reservation_scan(0x2d,None,Mods{ctrl:true,..plain},true),None);
    }
}

#[cfg(any(windows,test))]
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub(crate) enum RecoveryPairResult {Complete,NoInput,ReleaseFailed}

/// Once a down was admitted, physical up must not depend on a later hit/focus.
/// `release` must contain only LEFTUP: no down, absolute point or mouse movement.
#[cfg(any(windows,test))]
pub(crate) fn recovery_pair(send:impl FnOnce()->u32,release:impl FnOnce()->u32)->RecoveryPairResult {
    match send(){2=>RecoveryPairResult::Complete,1=>if release()==1{RecoveryPairResult::Complete}else{RecoveryPairResult::ReleaseFailed},_=>RecoveryPairResult::NoInput}
}

#[cfg(test)]
mod recovery_pair_tests {
    use super::*;
    use std::cell::Cell;
    #[test]
    fn a_partial_click_releases_once_after_focus_changed_without_a_phantom_release_for_zero_downs() {
        for admitted in [0,1,2] {
            let releases=Cell::new(0);let changed=Cell::new(false);
            let result=recovery_pair(||{changed.set(true);admitted},||{
                assert!(changed.get());releases.set(releases.get()+1);1
            });
            assert_eq!(releases.get(),u32::from(admitted==1));
            assert_eq!(result,if admitted==0{RecoveryPairResult::NoInput}else{RecoveryPairResult::Complete});
        }
        assert_eq!(recovery_pair(||1,||0),RecoveryPairResult::ReleaseFailed);
    }
}

#[cfg(any(windows,test))]
#[derive(Default)]
pub(crate) struct PopupIntent {down:Option<(u32,ReplayTarget)>}
#[cfg(any(windows,test))]
impl PopupIntent {
    /// Consume one complete cancellation gesture before any platform mutation.
    pub fn observe(&mut self,vk:u32,down:bool,mods:writepilot_core::keys::Mods,target:Option<ReplayTarget>,enabled:bool)->Option<ReplayTarget>{
        if !enabled{self.down=None;return None;}
        let plain=!mods.ctrl && !mods.win && !mods.shift && (vk==0x73 || !mods.alt);
        if down && self.down.is_none() && plain && (vk==0x1b || (vk==0x73 && mods.alt)) {
            self.down=target.map(|target|(vk,target));None
        }else if !down {
            self.down.take().filter(|(key,source)|*key==vk && plain && Some(*source)==target).map(|(_,target)|target)
        }else{None}
    }
}
#[cfg(test)]
mod popup_intent_tests {
    use super::*;
    use writepilot_core::keys::Mods;
    #[test]
    fn one_plain_pair_consumes_once_while_autorepeat_changed_targets_and_shortcuts_never_close(){
        let a=ReplayTarget{foreground:100,focus:100,pid:20};let b=ReplayTarget{foreground:101,..a};let plain=Mods::default();
        let mut intent=PopupIntent::default();
        assert_eq!(intent.observe(0x1b,true,plain,Some(a),true),None);
        assert_eq!(intent.observe(0x1b,true,plain,Some(a),true),None);
        assert_eq!(intent.observe(0x1b,false,plain,Some(a),true),Some(a));
        assert_eq!(intent.observe(0x1b,false,plain,Some(a),true),None);
        intent.observe(0x1b,true,plain,Some(a),true);
        assert_eq!(intent.observe(0x1b,false,plain,Some(b),true),None);
        intent.observe(0x1b,true,Mods{ctrl:true,..plain},Some(a),true);
        assert_eq!(intent.observe(0x1b,false,plain,Some(a),true),None);
        intent.observe(0x1b,true,plain,Some(a),true);
        assert_eq!(intent.observe(0x1b,false,plain,Some(a),false),None);
        intent.observe(0x73,true,plain,Some(a),true);
        assert_eq!(intent.observe(0x73,false,plain,Some(a),true),None);
        intent.observe(0x73,true,Mods{alt:true,..plain},Some(a),true);
        assert_eq!(intent.observe(0x73,false,plain,Some(a),true),Some(a));
    }
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MouseHookAction {
    Keep,
    Install,
    Remove,
}

#[cfg(any(windows, test))]
pub(crate) fn mouse_hook_action(quiet: bool, installed: bool, busy: bool) -> MouseHookAction {
    match (!quiet || busy, installed) {
        (true, false) => MouseHookAction::Install,
        (false, true) => MouseHookAction::Remove,
        _ => MouseHookAction::Keep,
    }
}

#[cfg(any(windows, test))]
pub(crate) fn mouse_hook_install_state(
    removed_for_quiet: bool,
    result: Result<u64, String>,
) -> Option<crate::HookState> {
    use crate::HookState;

    match result {
        Ok(_) if removed_for_quiet => None,
        Ok(duration_ms) => Some(HookState::Reinstalled {
            reason: "native draft mouse hook restored".into(),
            duration_ms,
            probe: None,
        }),
        Err(error) => Some(HookState::Unavailable {
            reason: format!("native draft mouse hook retry failed: {error}"),
        }),
    }
}

#[cfg(any(windows, test))]
pub(crate) fn mouse_capture_ok(installed: bool, quiet: bool) -> bool {
    installed || quiet
}

#[cfg(any(windows, test))]
pub(crate) fn draft_capture_available(keyboard_owned: bool, mouse_installed: bool) -> bool {
    keyboard_owned && mouse_installed
}

#[cfg(any(windows, test))]
pub(crate) fn capture_repairs(keyboard_failed: bool, mouse_installed: bool, quiet: bool) -> (bool, bool) {
    (keyboard_failed, !mouse_capture_ok(mouse_installed, quiet))
}

#[cfg(any(windows, test))]
pub(crate) fn decide_quiet_key(
    gate: &mut KeyGate, event: KeyEvent, now: u64,
) -> (Decision, Option<writepilot_core::keys::RewritePass>) {
    use writepilot_core::keys::{PresentationVisibility, RewritePass};

    let decision = gate.decide_with_visibility(event, now, PresentationVisibility::NONE);
    let mut rewrite_pass = gate.take_rewrite_pass();
    if let Decision::Swallow(Some(command)) = &decision
        && !matches!(command, Command::ToggleApp | Command::ToggleGlobal)
    {
        // A snapshot can still describe the previous field. Release the decision's
        // paired key before passing the press through to the foreground window.
        let _ = gate.decide(KeyEvent { down: false, ..event }, now);
        if matches!(command, Command::Rewrite | Command::RecheckRewrite { .. }) {
            rewrite_pass = Some(RewritePass::NoField);
        }
        return (Decision::Pass, rewrite_pass);
    }
    (decision, rewrite_pass)
}

#[cfg(test)]
mod mouse_recovery_tests {
    use super::{
        MouseHookAction, capture_repairs, draft_capture_available, mouse_capture_ok,
        mouse_hook_action, mouse_hook_install_state,
    };

    #[test]
    fn draft_capture_requires_both_hooks_even_if_quiet_capture_is_healthy() {
        let mouse_installed = false;
        assert!(mouse_capture_ok(mouse_installed, true));
        assert!(!draft_capture_available(true, mouse_installed));
        assert!(!draft_capture_available(false, true));
        assert!(draft_capture_available(true, true));
    }
    use crate::HookState;

    #[test]
    fn successful_mouse_resume_after_quiet_emits_no_hook_state() {
        assert_eq!(mouse_hook_install_state(true, Ok(3)), None);
    }

    #[test]
    fn successful_mouse_recovery_reports_reinstallation() {
        assert!(matches!(
            mouse_hook_install_state(false, Ok(3)),
            Some(HookState::Reinstalled { duration_ms: 3, probe: None, .. })
        ));
    }

    #[test]
    fn failed_mouse_install_reports_unavailable_for_either_removal_cause() {
        for removed_for_quiet in [false, true] {
            assert!(matches!(
                mouse_hook_install_state(removed_for_quiet, Err("denied".into())),
                Some(HookState::Unavailable { .. })
            ));
        }
    }

    #[test]
    fn initial_mouse_failure_is_retried_without_reinstalling_a_healthy_keyboard(){
        let keyboard=true;let mut mouse=false;let (retry_keyboard,retry_mouse)=capture_repairs(false,mouse,false);
        assert!(!retry_keyboard);assert!(retry_mouse,"healthy keyboard probes must not hide missing mouse capture");
        if retry_mouse{mouse=true;}
        assert!(keyboard&&mouse);assert_eq!(capture_repairs(false,mouse,false),(false,false));
        assert_eq!(capture_repairs(true,true,false),(true,false));
    }

    #[test]
    fn watchdog_leaves_a_deliberately_paused_mouse_hook_alone() {
        assert_eq!(capture_repairs(false, false, true), (false, false));
        assert_eq!(capture_repairs(true, false, true), (true, false));
    }

    #[test]
    fn mouse_hook_pauses_only_after_capture_drains_and_resumes_when_needed() {
        use MouseHookAction::{Install, Keep, Remove};
        for (quiet, installed, busy, expected) in [
            (false, false, false, Install),
            (false, false, true, Install),
            (false, true, false, Keep),
            (false, true, true, Keep),
            (true, false, false, Keep),
            (true, false, true, Install),
            (true, true, false, Remove),
            (true, true, true, Keep),
        ] {
            assert_eq!(mouse_hook_action(quiet, installed, busy), expected,
                "quiet={quiet}, installed={installed}, busy={busy}");
        }
    }

    #[test]
    fn quiet_keyboard_takes_global_shortcuts_but_passes_stale_field_commands() {
        use super::decide_quiet_key;
        use writepilot_core::keys::{Bindings, Chord, Command, Decision, KeyEvent, KeyGate, KeySnapshot, RewritePass, CTRL};

        let mut gate = KeyGate::default();
        let rewrite = Chord::new(0x20, CTRL);
        let toggle = Chord::new(0x22, CTRL);
        gate.publish(KeySnapshot {
            bindings: Bindings { rewrite: Some(rewrite), toggle_global: Some(toggle), ..Bindings::default() },
            toggle_global: true,
            rewrite: true,
            ..KeySnapshot::default()
        });
        let key = |scan, down| KeyEvent { scan, down, mods: CTRL, own: false, numpad: None };
        assert_eq!(decide_quiet_key(&mut gate, key(rewrite.scan, true), 1),
            (Decision::Pass, Some(RewritePass::NoField)));
        assert_eq!(decide_quiet_key(&mut gate, key(rewrite.scan, false), 2), (Decision::Pass, None));
        assert_eq!(decide_quiet_key(&mut gate, key(toggle.scan, true), 3),
            (Decision::Swallow(Some(Command::ToggleGlobal)), None));
        assert_eq!(decide_quiet_key(&mut gate, key(toggle.scan, false), 4), (Decision::Swallow(None), None));
    }

    #[test]
    fn quiet_keyboard_consumes_the_gate_reason_on_the_rewrite_press() {
        use super::decide_quiet_key;
        use writepilot_core::keys::{Bindings, Chord, Decision, KeyEvent, KeyGate, KeySnapshot, RewritePass, CTRL, NO_MODS};

        let mut gate = KeyGate::default();
        let rewrite = Chord::new(0x13, CTRL);
        gate.publish(KeySnapshot {
            bindings: Bindings { rewrite: Some(rewrite), ..Bindings::default() },
            rewrite_block: Some(RewritePass::Unreadable),
            ..KeySnapshot::default()
        });
        let press = KeyEvent { scan: rewrite.scan, down: true, mods: rewrite.mods, own: false, numpad: None };
        assert_eq!(decide_quiet_key(&mut gate, press, 1), (Decision::Pass, Some(RewritePass::Unreadable)));
        assert_eq!(gate.take_rewrite_pass(), None);
        assert_eq!(decide_quiet_key(&mut gate, KeyEvent { down: false, ..press }, 2), (Decision::Pass, None));
        assert_eq!(decide_quiet_key(&mut gate, KeyEvent { mods: NO_MODS, ..press }, 3), (Decision::Pass, None));
    }
}

#[cfg(test)]
mod confirmed_replay_tests {
    use super::*;
    use writepilot_core::keys::{KeySnapshot, Offered, PresentationVisibility, NO_MODS, SCAN_ABOVE_TAB, SCAN_ESC, SCAN_SPACE, SCAN_TAB};

    const TARGET: ReplayTarget = ReplayTarget { foreground: 1, focus: 2, pid: 3 };
    const ORIGINAL: ReplayStamp = ReplayStamp { at_ms: 100, valid_until: 350,
        lineage: Some(7), shown_end: Some(12), target: TARGET };

    fn offer(start: usize, words: Vec<(usize, bool)>, end: usize) -> KeySnapshot {
        KeySnapshot {
            valid_until: 900,
            offered: Some(Offered { lineage: 7, start, words, end, esc: true }),
            ..KeySnapshot::default()
        }
    }

    fn key(scan: u16, down: bool, replay: Option<ReplayStamp>) -> BufferedKey {
        BufferedKey { scan, down, numpad: None, extended: scan > 0xff, replay }
    }

    fn event(scan: u16, down: bool) -> KeyEvent {
        KeyEvent { scan, down, mods: NO_MODS, numpad: None, own: false }
    }

    #[test]
    fn replayed_tab_in_rewrite_source_belongs_to_rewrite_before_suggestion() {
        use writepilot_core::keys::Chord;

        let mut gate = KeyGate::default();
        gate.set_rewrite_source(Some(RewriteSource { foreground: TARGET.foreground, pid: TARGET.pid }));
        let tab = event(SCAN_TAB, true);
        let candidate = offer(4, vec![(8, false)], 8);
        assert_eq!(confirmed_accept_head(&mut gate, candidate, &[key(SCAN_TAB, true, Some(ORIGINAL))],
            TARGET, NO_MODS, 700), None);

        assert_eq!(decide_replayed_key_with_visibility(&mut gate, tab, Some(ORIGINAL),
            Some(TARGET), 700, PresentationVisibility::NONE),
            Decision::Swallow(Some(Command::RewriteKey { key: Chord::new(SCAN_TAB, NO_MODS), what: writepilot_core::keys::RewriteKey::Next })));
        assert_eq!(gate.decide(event(SCAN_TAB, false), 701), Decision::Swallow(None));

        let other = ReplayTarget { foreground: 9, ..TARGET };
        assert_eq!(decide_replayed_key_with_visibility(&mut gate, tab, Some(ORIGINAL),
            Some(other), 702, PresentationVisibility::NONE), Decision::Pass);
    }

    #[test]
    fn confirmed_presses_take_over_the_lease_with_no_native_replay_in_between() {
        let state = KeyboardDelayState::default();
        let mut gate = KeyGate::default();
        gate.publish(offer(0, vec![(4, false), (8, false), (12, false)], 12));
        assert_eq!(gate.decide(event(SCAN_TAB, true), 50),
            Decision::Swallow(Some(Command::AcceptWord { lineage: 7, from: 0, to: 4, space: false })));
        gate.publish(KeySnapshot::default());
        state.begin_accept_hold();
        let first = state.accept_lease();
        for down in [false, true, false, true, false] {
            assert!(state.record(key(SCAN_TAB, down, Some(ORIGINAL))));
        }
        let mut lease = first;
        for (candidate, command) in [
            (offer(4, vec![(8, false), (12, false)], 12), Command::AcceptWord { lineage: 7, from: 4, to: 8, space: false }),
            (offer(8, vec![(12, false)], 12), Command::AcceptWord { lineage: 7, from: 8, to: 12, space: false }),
        ] {
            let (next, accepted) = state.transfer_accept_to_head(lease, 700, |queue| {
                let (count, press, command) =
                    confirmed_accept_head(&mut gate, candidate, queue, TARGET, NO_MODS, 700)?;
                Some((count, (press, command)))
            }).unwrap();
            assert_eq!(accepted, (key(SCAN_TAB, true, Some(ORIGINAL)), command));
            gate.hold_transferred_press(accepted.0.scan, 700);
            assert!(gate.snapshot().offered.is_none());
            assert!(!state.owns_accept(lease));
            lease = next;
            assert!(state.owns_accept(lease));
            assert_eq!(lease.generation, first.generation);
            assert_eq!(lease.deadline_ms, first.deadline_ms);
        }
        assert!(state.release_accept_lease(lease));
        let mut native = Vec::new();
        state.replay(|keys, abort| {
            assert!(!abort);
            for k in keys {
                if gate.decide(event(k.scan, k.down), 701) == Decision::Pass { native.push(k.scan); }
            }
            true
        });
        assert!(native.is_empty());
    }

    #[test]
    fn unpublished_words_and_accept_all_wait_for_the_new_boundary() {
        for (scan, stamp, next, visible_command) in [
            (SCAN_TAB, ReplayStamp { shown_end: Some(8), ..ORIGINAL }, offer(8, vec![(12, false)], 12),
                Command::AcceptWord { lineage: 7, from: 8, to: 12, space: false }),
            (SCAN_ABOVE_TAB, ORIGINAL, offer(4, vec![(8, false), (12, false), (16, false)], 16),
                Command::AcceptAll { lineage: 7, from: 4, to: 16 }),
        ] {
            let mut gate = KeyGate::default();
            assert_eq!(confirmed_accept_head(&mut gate, next.clone(), &[key(scan, true, Some(stamp))],
                TARGET, NO_MODS, 700), None);
            gate.publish(next);
            assert_eq!(decide_replayed_key_with_visibility(&mut gate, event(scan, true),
                Some(stamp), Some(TARGET), 700, PresentationVisibility::ALL), Decision::Swallow(Some(visible_command)));
            assert_eq!(gate.decide(event(scan, false), 701), Decision::Swallow(None));
        }

        let mut gate = KeyGate::default();
        let next = confirmed_accept_head(&mut gate, offer(4, vec![(8, false), (12, false)], 12),
            &[key(SCAN_ABOVE_TAB, true, Some(ORIGINAL))], TARGET, NO_MODS, 700);
        assert_eq!(next, Some((1, key(SCAN_ABOVE_TAB, true, Some(ORIGINAL)),
            Command::AcceptAll { lineage: 7, from: 4, to: 12 })));
    }

    #[test]
    fn first_visible_word_does_not_authorize_a_held_tab_to_accept_the_unshown_tail() {
        let mut gate = KeyGate::default();
        gate.publish(offer(0, vec![(5, false), (9, false), (17, false)], 17));
        let tab = event(SCAN_TAB, true);
        let released = event(SCAN_TAB, false);
        let visibility = PresentationVisibility { offered_end: 5, ..PresentationVisibility::ALL };
        let first = gate.decide_with_visibility(tab, 50, visibility);
        assert_eq!(first,
            Decision::Swallow(Some(Command::AcceptWord { lineage: 7, from: 0, to: 5, space: false })));
        let origin = acceptance_replay_origin(gate.snapshot(), &first, 50, Some(TARGET),
            visibility.offered.then_some(visibility.offered_end));
        gate.publish(KeySnapshot::default());
        let stamp = capture_replay_stamp(gate.snapshot(), 100, TARGET, None, origin, Some(TARGET));
        let queue = [key(SCAN_TAB, false, Some(stamp)), key(SCAN_TAB, true, Some(stamp))];
        let remainder = offer(5, vec![(9, false), (17, false)], 17);

        assert_eq!(confirmed_accept_head(&mut gate, remainder.clone(), &queue, TARGET, NO_MODS, 110), None);
        assert_eq!(stamp.shown_end, Some(5));
        gate.publish(remainder);
        assert_eq!(gate.decide(released, 110), Decision::Swallow(None));
        for (visibility, expected) in [
            (PresentationVisibility::NONE, Decision::Pass),
            (PresentationVisibility { offered_end: 9, ..PresentationVisibility::ALL },
                Decision::Swallow(Some(Command::AcceptWord { lineage: 7, from: 5, to: 9, space: false }))),
        ] {
            assert_eq!(decide_replayed_key_with_visibility(&mut gate.clone(), tab, Some(stamp),
                Some(TARGET), 110, visibility), expected);
        }
    }

    #[test]
    fn a_physical_stamp_at_the_old_visible_end_defers_the_new_word_in_the_real_queue() {
        let state = KeyboardDelayState::default();
        let original = offer(0, vec![(4, false), (8, false)], 8);
        let mut gate = KeyGate::default();
        gate.publish(original.clone());
        assert_eq!(gate.decide(event(SCAN_TAB, true), 50),
            Decision::Swallow(Some(Command::AcceptWord { lineage: 7, from: 0, to: 4, space: false })));
        gate.decide(event(SCAN_TAB, false), 51);
        let accepted = gate.decide(event(SCAN_TAB, true), 60);
        assert_eq!(accepted,
            Decision::Swallow(Some(Command::AcceptWord { lineage: 7, from: 4, to: 8, space: false })));
        let origin = acceptance_replay_origin(&original, &accepted, 60, Some(TARGET), Some(usize::MAX));
        gate.publish(KeySnapshot::default());
        state.begin_accept_hold();
        let lease = state.accept_lease();
        let remainder = offer(8, vec![(12, false)], 12);
        let released = key(SCAN_TAB, false, Some(capture_replay_stamp(
            gate.snapshot(), 90, TARGET, None, origin, Some(TARGET))));
        let pressed = key(SCAN_TAB, true, Some(capture_replay_stamp(
            gate.snapshot(), 100, TARGET, None, origin, Some(TARGET))));
        assert_eq!(pressed.replay.unwrap().shown_end, Some(8));
        assert!(state.record(released));
        assert!(state.record(pressed));

        assert_eq!(state.transfer_accept_to_head(lease, 700, |queue| {
            let (count, _, command) = confirmed_accept_head(&mut gate, remainder.clone(),
                queue, TARGET, NO_MODS, 700)?;
            Some((count, command))
        }), None);
        assert!(state.owns_accept(lease));
        assert!(state.release_accept_lease(lease));
        assert_eq!(state.take_replay_batch(), [released, pressed]);
        gate.publish(remainder);
        assert_eq!(gate.decide(event(SCAN_TAB, false), 701), Decision::Swallow(None));
        assert_eq!(decide_replayed_key_with_visibility(&mut gate, event(SCAN_TAB, true), pressed.replay,
            Some(TARGET), 701, PresentationVisibility::ALL),
            Decision::Swallow(Some(Command::AcceptWord { lineage: 7, from: 8, to: 12, space: false })));
    }

    #[test]
    fn declined_transfer_replays_the_original_press_before_the_tail() {
        for (visibility, expected, native_scans) in [
            (PresentationVisibility::NONE, Decision::Pass, vec![SCAN_TAB, SCAN_TAB, 0x1e]),
            (PresentationVisibility::ALL,
                Decision::Swallow(Some(Command::AcceptWord { lineage: 7, from: 4, to: 8, space: false })),
                vec![0x1e]),
        ] {
            let state = KeyboardDelayState::default();
            let mut gate = KeyGate::default();
            let candidate = offer(4, vec![(8, false), (12, false)], 12);
            gate.publish(candidate.clone());
            let press = key(SCAN_TAB, true, Some(ORIGINAL));
            let released = key(SCAN_TAB, false, Some(ORIGINAL));
            let letter = key(0x1e, true, Some(ORIGINAL));
            state.begin_accept_hold();
            let lease = state.accept_lease();
            for buffered in [press, released, letter] { assert!(state.record(buffered)); }
            let (next, selected) = state.transfer_accept_to_head(lease, 700, |queue| {
                let (count, selected, _) = confirmed_accept_head(&mut gate, candidate, queue, TARGET, NO_MODS, 700)?;
                Some((count, selected))
            }).unwrap();
            assert!(!state.owns_accept(lease));
            assert_eq!(selected, press);
            state.requeue_transferred_press(selected);
            assert!(state.release_accept_lease(next));
            assert!(!state.owns_accept(next));

            let queue = state.take_replay_batch();
            assert_eq!(queue, [press, released, letter]);
            let decisions: Vec<_> = queue.iter().map(|key| decide_replayed_key_with_visibility(
                &mut gate, event(key.scan, key.down), key.replay, Some(TARGET), 701, visibility)).collect();
            assert_eq!(decisions[0], expected);
            let passed: Vec<_> = queue.iter().zip(decisions)
                .filter_map(|(key, decision)| (decision == Decision::Pass).then_some(key.scan)).collect();
            assert_eq!(passed, native_scans);
        }
    }

    #[test]
    fn shift_at_the_head_and_shift_tab_block_the_continuation() {
        let shift = Mods { shift: true, ..NO_MODS };
        for (queue, mods) in [
            (vec![key(0x2a, true, Some(ORIGINAL)), key(SCAN_TAB, true, Some(ORIGINAL))], NO_MODS),
            (vec![key(SCAN_TAB, true, Some(ORIGINAL))], shift),
        ] {
            let state = KeyboardDelayState::default();
            state.begin_accept_hold();
            let lease = state.accept_lease();
            for &buffered in &queue { assert!(state.record(buffered)); }
            let mut gate = KeyGate::default();
            assert_eq!(state.transfer_accept_to_head(lease, 700, |head| {
                let (count, _, command) = confirmed_accept_head(&mut gate,
                    offer(4, vec![(8, false)], 8), head, TARGET, mods, 700)?;
                Some((count, command))
            }), None);
            assert!(state.owns_accept(lease));
            assert_eq!(state.take_replay_batch(), queue);
        }
    }

    #[test]
    fn repeated_tab_down_without_a_release_does_not_transfer_or_accept() {
        let mut gate = KeyGate::default();
        gate.publish(offer(0, vec![(4, false), (8, false)], 8));
        assert_eq!(gate.decide(event(SCAN_TAB, true), 50),
            Decision::Swallow(Some(Command::AcceptWord { lineage: 7, from: 0, to: 4, space: false })));
        let state = KeyboardDelayState::default();
        state.begin_accept_hold();
        let lease = state.accept_lease();
        let repeat = key(SCAN_TAB, true, Some(ORIGINAL));
        let release = key(SCAN_TAB, false, Some(ORIGINAL));
        for buffered in [repeat, repeat, release] { assert!(state.record(buffered)); }
        let remainder = KeySnapshot { valid_until: 1_400, ..offer(4, vec![(8, false)], 8) };
        for now in [700, 1_250] {
            assert_eq!(state.transfer_accept_to_head(lease, now, |head| {
                let (count, _, command) = confirmed_accept_head(&mut gate, remainder.clone(),
                    head, TARGET, NO_MODS, now)?;
                Some((count, command))
            }), None, "the repeat was captured before the missing-release timeout");
        }
        assert!(state.release_accept_lease(lease));
        let queue = state.take_replay_batch();
        assert_eq!(queue, [repeat, repeat, release]);
        gate.publish(remainder);
        for key in queue {
            assert_eq!(decide_replayed_key(&mut gate, event(key.scan, key.down), key.replay, Some(TARGET), 701),
                Decision::Swallow(None));
        }
        assert_eq!(gate.decide(event(SCAN_TAB, true), 702),
            Decision::Swallow(Some(Command::AcceptWord { lineage: 7, from: 4, to: 8, space: false })));
    }

    #[test]
    fn missing_expired_or_mismatched_stamps_leave_the_fifo_unchanged() {
        let state = KeyboardDelayState::default();
        state.begin_accept_hold();
        let lease = state.accept_lease();
        for stamp in [
            None,
            Some(ReplayStamp { at_ms: 350, ..ORIGINAL }),
            Some(ReplayStamp { target: ReplayTarget { focus: 9, ..TARGET }, ..ORIGINAL }),
            Some(ReplayStamp { lineage: Some(8), ..ORIGINAL }),
        ] {
            let buffered = key(SCAN_TAB, true, stamp);
            assert!(state.record(buffered));
            let mut gate = KeyGate::default();
            assert_eq!(state.transfer_accept_to_head(lease, 700, |queue| {
                let (count, _, command) = confirmed_accept_head(&mut gate,
                    offer(4, vec![(8, false)], 8), queue, TARGET, NO_MODS, 700)?;
                Some((count, command))
            }), None);
            assert!(state.owns_accept(lease));
            assert_eq!(state.take_replay_batch(), [buffered]);
        }
    }

    #[test]
    fn postponed_tab_never_overtakes_a_letter_space_arrow_or_escape() {
        for scan in [0x1e, SCAN_SPACE, 0xe04b, SCAN_ESC] {
            let mut gate = KeyGate::default();
            let candidate = offer(4, vec![(8, false)], 8);
            let queue = [key(scan, true, Some(ORIGINAL)), key(SCAN_TAB, true, Some(ORIGINAL))];
            assert_eq!(confirmed_accept_head(&mut gate, candidate.clone(), &queue, TARGET, NO_MODS, 700), None);
            gate.publish(candidate);
            let first = gate.decide(event(scan, true), 700);
            if scan == SCAN_ESC {
                assert_eq!(first, Decision::Swallow(Some(Command::Dismiss { lineage: 7 })));
            } else {
                assert_eq!(first, Decision::Pass);
            }
            assert_eq!(decide_replayed_key_with_visibility(&mut gate, event(SCAN_TAB, true), Some(ORIGINAL),
                Some(TARGET), 700, PresentationVisibility::ALL), Decision::Pass);
        }
    }

    #[test]
    fn physical_press_during_pending_draw_inherits_only_the_original_visible_end() {
        let pending = offer(4, vec![(8, false), (12, false), (16, false)], 16);
        assert_eq!(capture_replay_stamp(&pending, 200, TARGET, None, Some(ORIGINAL), Some(TARGET)),
            ReplayStamp { at_ms: 200, ..ORIGINAL });
        assert_eq!(capture_replay_stamp(&pending, 350, TARGET, None, Some(ORIGINAL), Some(TARGET)).shown_end, None);
        assert_eq!(capture_replay_stamp(&pending, 200, TARGET, Some(usize::MAX), Some(ORIGINAL), Some(TARGET)).shown_end, Some(16));
        assert_eq!(capture_replay_stamp(&pending, 200, TARGET, Some(8),
            Some(ORIGINAL), Some(TARGET)).shown_end, Some(8));
    }

    #[test]
    fn expired_or_aborted_delay_cannot_transfer_the_acceptance() {
        let state = KeyboardDelayState::default();
        state.begin_accept_hold();
        let lease = state.accept_lease();
        assert!(state.record(key(SCAN_TAB, true, Some(ORIGINAL))));
        assert_eq!(state.transfer_accept_to_head(lease, lease.deadline_ms, |_| Some((1, 42))), None);
        assert!(state.expire(lease.generation));
        assert_eq!(state.transfer_accept_to_head(lease, 0, |_| Some((1, 42))), None);
    }
}
