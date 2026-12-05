//! Opaque RAM-only proof that a source still belongs to the same window lifetime.
use std::{
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

struct State {
    valid: AtomicBool,
    check: Box<dyn Fn() -> bool + Send + Sync>,
}
#[derive(Clone)]
pub struct SourceLease(Arc<State>);
impl SourceLease {
    pub fn new(check: impl Fn() -> bool + Send + Sync + 'static) -> Option<Self> {
        if !check() {
            return None;
        }
        Some(Self(Arc::new(State {
            valid: AtomicBool::new(true),
            check: Box::new(check),
        })))
    }
    pub fn is_current(&self) -> bool {
        if !self.0.valid.load(Ordering::Acquire) {
            return false;
        }
        if !(self.0.check)() {
            self.revoke();
            return false;
        }
        self.0.valid.load(Ordering::Acquire)
    }
    fn revoke(&self) {
        self.0.valid.store(false, Ordering::Release);
    }
}
impl PartialEq for SourceLease {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for SourceLease {}
impl fmt::Debug for SourceLease {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SourceLease(..)")
    }
}

#[cfg(any(windows, test))]
fn is_window_lifetime_event(event: u32, object: i32, child: i32) -> bool {
    // winuser.h values, also used by the portable tests.
    const EVENT_OBJECT_CREATE: u32 = 0x8000;
    const EVENT_OBJECT_DESTROY: u32 = 0x8001;
    matches!(event, EVENT_OBJECT_CREATE | EVENT_OBJECT_DESTROY)
        && crate::is_window_object(object, child)
}

#[cfg(any(windows, test))]
#[derive(Default)]
pub(crate) struct LeaseRegistry(Vec<(crate::Target, std::sync::Weak<State>)>);
#[cfg(any(windows, test))]
impl LeaseRegistry {
    pub(crate) fn obtain(
        &mut self,
        target: &crate::Target,
        issue: impl FnOnce() -> Option<SourceLease>,
    ) -> Option<SourceLease> {
        // The registry proves window lifetime, not individual UIA fields. Full RuntimeId remains
        // mandatory in the runtime cache, but retaining aliases here would grow for a live window.
        let window = crate::Target { foreground: target.foreground, focus: target.focus, pid: target.pid,
            element: 0, element_id: Vec::new() };
        let target = &window;
        self.0.retain(|(_, weak)| weak.strong_count() != 0);
        if let Some(lease) = self.0.iter().find_map(|(key, weak)| {
            (key == target)
                .then(|| weak.upgrade())
                .flatten()
                .map(SourceLease)
        }) && lease.is_current()
        {
            return Some(lease);
        }
        let lease = issue()?;
        self.0.retain(|(key, _)| key != target);
        self.0.push((target.clone(), Arc::downgrade(&lease.0)));
        Some(lease)
    }
    pub(crate) fn revoke_window(&mut self, window: isize) {
        self.0.retain(|(target, weak)| {
            if target.foreground == window || target.focus == window {
                if let Some(state) = weak.upgrade() {
                    SourceLease(state).revoke();
                }
                false
            } else {
                weak.strong_count() != 0
            }
        });
    }
    pub(crate) fn revoke_all(&mut self) {
        for (_, weak) in self.0.drain(..) {
            if let Some(state) = weak.upgrade() {
                SourceLease(state).revoke();
            }
        }
    }
}

#[cfg(windows)]
pub(crate) mod native {
    use super::*;
    use std::sync::Mutex;
    use windows::Win32::{
        Foundation::{CloseHandle, HANDLE, HWND, WAIT_TIMEOUT},
        System::Threading::{
            OpenProcess, OpenThread, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
            THREAD_QUERY_LIMITED_INFORMATION, THREAD_SYNCHRONIZE, WaitForSingleObject,
        },
        UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindow},
    };
    static REGISTRY: Mutex<LeaseRegistry> = Mutex::new(LeaseRegistry(Vec::new()));
    static ENABLED: AtomicBool = AtomicBool::new(false);
    // Retaining kernel objects prevents a reused numeric PID/TID from proving an old source alive.
    struct Handles(Vec<isize>);
    impl Drop for Handles {
        fn drop(&mut self) {
            for raw in &self.0 {
                unsafe {
                    let _ = CloseHandle(HANDLE(*raw as _));
                }
            }
        }
    }
    fn owner(window: isize) -> Option<(u32, u32)> {
        let hwnd = HWND(window as _);
        if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            return None;
        }
        let mut pid = 0;
        let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        (pid != 0 && tid != 0).then_some((pid, tid))
    }
    pub(crate) fn enable(ok: bool) {
        ENABLED.store(false, Ordering::Release);
        if let Ok(mut registry) = REGISTRY.lock() {
            registry.revoke_all();
        }
        ENABLED.store(ok, Ordering::Release);
    }
    pub(crate) fn revoke(window: isize) {
        if let Ok(mut registry) = REGISTRY.lock() {
            registry.revoke_window(window);
        }
    }
    fn proof(target: &crate::Target) -> Option<SourceLease> {
        let root = owner(target.foreground)?;
        let focus = owner(target.focus)?;
        if focus.0 != target.pid {
            return None;
        }
        let mut handles = Handles(Vec::new());
        for (pid, tid) in [root, focus] {
            let process = unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    false,
                    pid,
                )
            }
            .ok()?;
            handles.0.push(process.0 as isize);
            let thread = unsafe {
                OpenThread(
                    THREAD_QUERY_LIMITED_INFORMATION | THREAD_SYNCHRONIZE,
                    false,
                    tid,
                )
            }
            .ok()?;
            handles.0.push(thread.0 as isize);
        }
        let target = target.clone();
        SourceLease::new(move || {
            ENABLED.load(Ordering::Acquire)
                && owner(target.foreground) == Some(root)
                && owner(target.focus) == Some(focus)
                && handles
                    .0
                    .iter()
                    .all(|raw| unsafe { WaitForSingleObject(HANDLE(*raw as _), 0) } == WAIT_TIMEOUT)
        })
    }

    use std::{
        sync::atomic::{AtomicI32, AtomicIsize},
        time::{Duration, Instant},
    };
    use windows::{
        Win32::UI::{
            Accessibility::{HWINEVENTHOOK, NotifyWinEvent, SetWinEventHook, UnhookWinEvent},
            WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, EVENT_OBJECT_CREATE,
                EVENT_OBJECT_NAMECHANGE, HWND_MESSAGE, MWMO_INPUTAVAILABLE,
                MsgWaitForMultipleObjectsEx, QS_ALLINPUT, WINDOW_EX_STYLE, WINEVENT_OUTOFCONTEXT,
                WS_POPUP,
            },
        },
        core::w,
    };
    const MARKER_OBJECT: i32 = 0x57504C54;
    static MARKER: AtomicIsize = AtomicIsize::new(0);
    static SENT: AtomicI32 = AtomicI32::new(0);
    static ACK: AtomicI32 = AtomicI32::new(0);
    static FENCING: AtomicBool = AtomicBool::new(false);

    pub(crate) struct EventGuard {
        hook: HWINEVENTHOOK,
        window: HWND,
    }
    impl EventGuard {
        pub(crate) fn install() -> Option<Self> {
            enable(false);
            let window = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!(""),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    None,
                    None,
                )
            }
            .ok()?;
            MARKER.store(window.0 as isize, Ordering::Release);
            let hook = unsafe {
                SetWinEventHook(
                    EVENT_OBJECT_CREATE,
                    EVENT_OBJECT_NAMECHANGE,
                    None,
                    Some(on_source_event),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                )
            };
            if hook.0.is_null() {
                MARKER.store(0, Ordering::Release);
                unsafe {
                    let _ = DestroyWindow(window);
                }
                return None;
            }
            enable(true);
            Some(Self { hook, window })
        }
    }
    impl Drop for EventGuard {
        fn drop(&mut self) {
            enable(false);
            MARKER.store(0, Ordering::Release);
            unsafe {
                let _ = UnhookWinEvent(self.hook);
                let _ = DestroyWindow(self.window);
            }
        }
    }
    unsafe extern "system" fn on_source_event(
        _: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        object: i32,
        child: i32,
        _: u32,
        _: u32,
    ) {
        // One hook orders the marker and lifecycle events. No COM, window messages or pumping here.
        if event == EVENT_OBJECT_NAMECHANGE
            && object == MARKER_OBJECT
            && hwnd.0 as isize == MARKER.load(Ordering::Acquire)
        {
            ACK.store(child, Ordering::Release);
        } else if is_window_lifetime_event(event, object, child) {
            revoke(hwnd.0 as isize);
        }
    }
    /// Sequential out-of-context delivery makes this ACK a fence for earlier lifecycle events.
    /// A fresh source read needs both fences; is_current() alone cannot certify a pending event queue.
    pub(crate) fn drain(mut pump: impl FnMut()) -> Option<()> {
        if !ENABLED.load(Ordering::Acquire) {
            return None;
        }
        if FENCING.swap(true, Ordering::AcqRel) {
            return None;
        }
        struct FenceGuard;
        impl Drop for FenceGuard {
            fn drop(&mut self) {
                FENCING.store(false, Ordering::Release);
            }
        }
        let _guard = FenceGuard;
        let old = SENT.load(Ordering::Acquire);
        let seq = old.checked_add(1)?;
        SENT.compare_exchange(old, seq, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        let window = MARKER.load(Ordering::Acquire);
        if window == 0 {
            return None;
        }
        unsafe {
            NotifyWinEvent(
                EVENT_OBJECT_NAMECHANGE,
                HWND(window as _),
                MARKER_OBJECT,
                seq,
            );
        }
        let deadline = Instant::now() + Duration::from_millis(30);
        while ACK.load(Ordering::Acquire) != seq {
            pump();
            if ACK.load(Ordering::Acquire) == seq {
                break;
            }
            if Instant::now() >= deadline || !ENABLED.load(Ordering::Acquire) {
                return None;
            }
            unsafe {
                MsgWaitForMultipleObjectsEx(None, 2, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }
        ENABLED.load(Ordering::Acquire).then_some(())
    }
    pub(crate) fn begin(
        foreground: isize,
        focus: isize,
        pid: u32,
        pump: impl FnMut(),
    ) -> Option<SourceLease> {
        drain(pump)?;
        let target = crate::Target {
            foreground,
            focus,
            pid,
            element: 0,
            element_id: Vec::new(),
        };
        // A provisional lease is registered before UIA. Lifecycle events revoke it even while no
        // complete element RuntimeId is available; unrelated windows do not invalidate this source.
        REGISTRY.lock().ok()?.obtain(&target, || proof(&target))
    }
    pub(crate) fn finish(
        target: &crate::Target,
        start: Option<SourceLease>,
        pump: impl FnMut(),
    ) -> Option<SourceLease> {
        let proof = start?;
        drain(pump)?;
        if !proof.is_current() || target.element == 0 || target.element_id.is_empty() {
            return None;
        }
        REGISTRY.lock().ok()?.obtain(target, || Some(proof))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::UI::WindowsAndMessaging::{
            CHILDID_SELF, EVENT_OBJECT_DESTROY, OBJID_CARET, OBJID_WINDOW,
        };
        // A queued lifecycle notification must be consumed before a fresh read can certify the old HWND/RuntimeId.
        #[test]
        fn window_memory_fence_drains_pending_lifecycle_before_reissuing_same_numeric_target() {
            let guard = EventGuard::install().expect("own hidden event marker");
            let window = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
                    w!(""),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .expect("own hidden source window");
            let hwnd = window.0 as isize;
            let pid = std::process::id();
            let target = crate::Target {
                foreground: hwnd,
                focus: hwnd,
                pid,
                element: 42,
                element_id: vec![42],
            };
            assert!(drain(crate::windows_impl::pump_events).is_some());
            let read_lease = || {
                let start = begin(hwnd, hwnd, pid, crate::windows_impl::pump_events);
                finish(&target, start, crate::windows_impl::pump_events).unwrap()
            };
            let old = read_lease();
            unsafe {
                NotifyWinEvent(EVENT_OBJECT_CREATE, window, OBJID_CARET.0, CHILDID_SELF as i32);
                NotifyWinEvent(EVENT_OBJECT_DESTROY, window, OBJID_CARET.0, CHILDID_SELF as i32);
            }
            drain(crate::windows_impl::pump_events).expect("ordered caret events");
            assert!(old.is_current());
            assert_eq!(old, read_lease());

            // Synthetic window events exercise the fence with the same numeric HWND/PID/TID.
            std::thread::spawn(move || unsafe {
                NotifyWinEvent(
                    EVENT_OBJECT_DESTROY,
                    HWND(hwnd as _),
                    OBJID_WINDOW.0,
                    CHILDID_SELF as i32,
                );
                NotifyWinEvent(
                    EVENT_OBJECT_CREATE,
                    HWND(hwnd as _),
                    OBJID_WINDOW.0,
                    CHILDID_SELF as i32,
                );
            })
            .join()
            .unwrap();
            assert!(
                old.is_current(),
                "the callback is deliberately still queued"
            );
            drain(crate::windows_impl::pump_events).expect("ordered lifecycle fence");
            assert!(!old.is_current());
            let fresh = read_lease();
            assert_ne!(old, fresh);
            let in_flight = begin(hwnd, hwnd, pid, crate::windows_impl::pump_events);
            std::thread::spawn(move || unsafe {
                NotifyWinEvent(
                    EVENT_OBJECT_DESTROY,
                    HWND(hwnd as _),
                    OBJID_WINDOW.0,
                    CHILDID_SELF as i32,
                );
            })
            .join()
            .unwrap();
            assert!(
                finish(&target, in_flight, crate::windows_impl::pump_events).is_none(),
                "lifecycle during UIA read"
            );
            let closing = read_lease();
            unsafe { DestroyWindow(window) }.expect("destroy the source window");
            drain(crate::windows_impl::pump_events).expect("ordered window destruction");
            assert!(!closing.0.valid.load(Ordering::Acquire), "the callback revoked the lease");
            assert!(!closing.is_current());

            unsafe {
                UnhookWinEvent(guard.hook).unwrap();
            }
            assert!(
                drain(crate::windows_impl::pump_events).is_none(),
                "missing marker ACK times out closed"
            );
            drop(guard);
            assert!(!fresh.is_current());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    fn target(window: isize) -> crate::Target {
        crate::Target {
            foreground: window,
            focus: window + 1,
            pid: 7,
            element: 42,
            element_id: vec![1, 42],
        }
    }
    #[test]
    fn only_create_and_destroy_of_the_window_itself_end_its_lifetime() {
        // EVENT_OBJECT_CREATE, EVENT_OBJECT_DESTROY
        for event in [0x8000, 0x8001] {
            assert!(is_window_lifetime_event(event, 0, 0)); // OBJID_WINDOW, CHILDID_SELF
            for (object, child, name) in [
                (-8, 0, "caret"),
                (-4, 0, "client"),
                (-4, 1, "client child"),
                (0, 1, "window child"),
                (1, 0, "custom object"),
                (-3, 0, "menu"),
                (-5, 0, "vertical scrollbar"),
                (-6, 0, "horizontal scrollbar"),
            ] {
                assert!(!is_window_lifetime_event(event, object, child), "{event:#x}: {name}");
            }
        }
        assert!(!is_window_lifetime_event(0x800c, 0, 0)); // EVENT_OBJECT_NAMECHANGE
    }
    // Removing lifecycle revocation would restore a hint into a reused HWND.
    #[test]
    fn source_lifetime_rejects_reused_window_but_keeps_other_window() {
        let mut registry = LeaseRegistry::default();
        let a = registry
            .obtain(&target(10), || SourceLease::new(|| true))
            .unwrap();
        let b = registry
            .obtain(&target(20), || SourceLease::new(|| true))
            .unwrap();
        registry.revoke_window(30);
        assert!(a.is_current());
        assert!(b.is_current());
        assert_eq!(
            a,
            registry
                .obtain(&target(10), || panic!("same source should reuse its lease"))
                .unwrap()
        );
        registry.revoke_window(11);
        assert!(!a.is_current());
        assert!(b.is_current());
        let replacement = registry
            .obtain(&target(10), || SourceLease::new(|| true))
            .unwrap();
        assert_ne!(a, replacement);
        registry.revoke_all();
        assert!(!replacement.is_current());
        assert!(!b.is_current());
    }
    #[test]
    fn live_window_registry_does_not_retain_every_field_runtime_id() {
        let mut registry = LeaseRegistry::default();
        let shared = registry.obtain(&target(10), || SourceLease::new(|| true)).unwrap();
        for id in 1..2000 {
            let mut field = target(10);
            field.element = id;
            field.element_id = vec![1, id as i32];
            registry.obtain(&field, || Some(shared.clone())).unwrap();
        }
        assert_eq!(registry.0.len(), 1, "only the live window binding belongs in the registry");
    }

    // Dropping process/thread proof must permanently invalidate the old lease.
    #[test]
    fn failed_proof_cannot_resurrect_an_old_source() {
        let live = Arc::new(AtomicBool::new(true));
        let state = live.clone();
        let lease = SourceLease::new(move || state.load(Ordering::Acquire)).unwrap();
        live.store(false, Ordering::Release);
        assert!(!lease.is_current());
        live.store(true, Ordering::Release);
        assert!(!lease.is_current());
        assert!(SourceLease::new(|| false).is_none());
    }
}
