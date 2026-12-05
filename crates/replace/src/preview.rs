//! Temporary, owned native RichEdit suffixes. No clipboard or user-text logging.
//! The portable projection is also the privacy boundary: an ambiguous reading of
//! a document with a draft is withheld, never passed to personalization/model code.

#[derive(Debug, Clone)]
pub struct Projection {
    pub target: writepilot_field::Target,
    pub before: String,
    pub suffix: String,
    pub from_ms: u64,
    pub until_ms: Option<u64>,
}

#[path = "preview_retention.rs"]
mod retention;
pub use retention::WordAnchor;

pub fn canonical(text: &str) -> String {
    text.replace("\r\n", "\n").replace(['\r', '\u{2028}', '\u{2029}'], "\n")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind { Native, Reservation }

#[derive(Debug, Clone, PartialEq)]
pub struct ReservationGeometry {
    pub field: writepilot_field::Rect,
    pub prefix_lines: Vec<writepilot_field::Rect>,
    pub native_line_step: Option<i32>,
    pub additional_lines: u8,
}

#[cfg(windows)]
#[path = "preview_reservation.rs"]
mod reservation;

#[cfg(any(windows, test))]
fn reservation_editor(class: &str) -> bool {
    class.contains("Ui::InputField::Inner")
}

#[cfg(any(windows, test))]
fn reservation_eligible(
    reading: &writepilot_field::Reading,
    supported_root: impl FnOnce(&writepilot_field::Target) -> bool,
) -> bool {
    reservation_editor(&reading.field.class_name)
        && !reading.target.element_id.is_empty()
        && supported_root(&reading.target)
}

impl Projection {
    pub fn applies(&self, reading: &writepilot_field::Reading) -> bool {
        self.target == reading.target && self.until_ms.is_none_or(|until| reading.at_ms <= until)
    }

    pub fn project(&self, reading: &mut writepilot_field::Reading) -> bool {
        if !self.applies(reading) {
            return true;
        }
        let f = &mut reading.field;
        if !f.readable || f.password || f.composing || f.has_selection || f.read_only {
            return false;
        }
        if canonical(&f.before) != canonical(&self.before) {
            return false;
        }
        let after = canonical(&f.after);
        if after == self.suffix {
            f.after.clear();
            true
        } else {
            // A read queued before insertion/after removal can still describe the
            // original document. No speculative suffix/substring stripping.
            after.is_empty()
        }
    }
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU8, AtomicI32, AtomicU32, AtomicU64, Ordering},
        mpsc,
    };
    use std::{
        fs::File,
        io::{Read, Write},
        time::Duration,
    };
    use windows::Win32::{
        Foundation::{
            CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE,
        },
        System::{
            Memory::{
                CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS,
                MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
            },
            SystemInformation::GetTickCount64,
            Threading::GetCurrentProcess,
        },
    };
    use windows::{
        Win32::{
            Foundation::HWND,
            System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
            UI::{
                Accessibility::AccessibleObjectFromWindow,
                Controls::RichEdit::{
                    ITextDocument, ITextFont, ITextRange, tomEnd, tomFalse, tomResume, tomStart, tomSuspend, tomTrue,
                },
                WindowsAndMessaging::{
                    ES_AUTOHSCROLL, ES_MULTILINE, ES_PASSWORD, ES_READONLY, GUITHREADINFO,
                    GWL_STYLE, GetClassNameW, GetForegroundWindow, GetGUIThreadInfo,
                    GetWindowLongPtrW, GetWindowThreadProcessId, IsWindow, OBJID_NATIVEOM,
                    WS_HSCROLL,
                },
            },
        },
        core::{BSTR, Interface},
    };
    use writepilot_hook::{
        AcceptCancellation, AcceptLease, AcceptOutcome, CleanupTransitions, Hook, InputBarrier,
        InputError, MutationRisk,
    };

    const LIMIT: usize = 16_000;
    const GREY: i32 = 0x0088_8888;
    static ENTRYPOINT_REGISTERED: AtomicBool = AtomicBool::new(false);
    const NOT_CALLED: i32 = i32::MIN;
    #[derive(Clone, Copy)]
    #[repr(u8)]
    enum Phase { None, PreviousClear, Window, UiaSource, NativeObject, Document, Caret, Font,
        Freeze, Undo, Text, Range, Grey, Selection, ScrollTail, Saved, Verify, Color,
        ResumeUndo, Paint, PaintVerify, Complete, InputIdle }
    const PHASES: [&str; 23] = ["none", "previous_clear", "window", "uia_source", "native_object", "document", "caret", "font",
        "freeze", "undo", "text", "range", "grey", "selection", "scroll_tail", "saved", "verify", "color",
        "resume_undo", "paint", "paint_verify", "complete", "input_idle"];
    const GATES: [&str; 16] = ["none", "eligible", "entrypoint", "unreadable", "read_only", "password", "composing",
        "selection", "after", "empty_before", "context_limit", "native_window", "helper_unavailable", "clearing", "suffix", "cancelled_source"];
    static ELIGIBILITY: AtomicU8 = AtomicU8::new(0);
    static SHOW_GATE: AtomicU8 = AtomicU8::new(0);
    static HOOK_READY: AtomicBool = AtomicBool::new(false);
    static HELPER_READY: AtomicBool = AtomicBool::new(false);
    static SPAWN_ERROR: AtomicI32 = AtomicI32::new(0);
    static SHOW_CALLS: AtomicU64 = AtomicU64::new(0);
    static RPC_SHOW_CALLS: AtomicU64 = AtomicU64::new(0);
    static PARENT_PHASE: AtomicU8 = AtomicU8::new(0);
    const PARENT_PHASES: [&str; 8] = ["none", "queued", "epoch_cancelled", "not_staged", "rpc", "visible", "rejected", "transport_error"];
    static PROJECTION_REJECTIONS: AtomicU64 = AtomicU64::new(0);
    static PROJECTION_BITS: AtomicU32 = AtomicU32::new(0);
    static SHOW_RESULT: AtomicU8 = AtomicU8::new(255);
    static SHOW_PHASE: AtomicU8 = AtomicU8::new(0);
    static SHOW_HRESULT: AtomicI32 = AtomicI32::new(NOT_CALLED);
    static SHOW_SOURCE_REFUSAL: AtomicU8 = AtomicU8::new(0);
    static POPUP_REQUESTS: AtomicU64 = AtomicU64::new(0);
    static POPUP_JOBS: AtomicU64 = AtomicU64::new(0);
    static POPUP_STAGE: AtomicU8 = AtomicU8::new(0);
    static POPUP_HRESULT: AtomicI32 = AtomicI32::new(NOT_CALLED);
    static POPUP_PROPERTY_VT:AtomicI32=AtomicI32::new(-1);
    static POPUP_PATTERN_HRESULT:AtomicI32=AtomicI32::new(NOT_CALLED);
    static POPUP_PATTERN_PRESENT:AtomicU8=AtomicU8::new(2);
    static TAIL_HRESULT: AtomicI32 = AtomicI32::new(NOT_CALLED);
    static RESTORE_HRESULT: AtomicI32 = AtomicI32::new(NOT_CALLED);
    // These atomics are process-local; the guardian returns only their closed
    // values over the existing private reply frame. They never contain text.
    static PHASE: AtomicU8 = AtomicU8::new(0);
    static NATIVE_HRESULT: AtomicI32 = AtomicI32::new(NOT_CALLED);
    static SOURCE_REFUSAL: AtomicU8 = AtomicU8::new(0);
    #[derive(Debug, Clone)]
    pub struct Diagnostics {
        pub eligibility: &'static str, pub show_gate: &'static str, pub hook_ready: bool, pub helper_ready: bool,
        pub spawn_error: i32, pub show_calls: u64, pub rpc_show_calls: u64, pub parent_phase: &'static str,
        pub spawn_phase: &'static str, pub own_job: u8, pub own_job_flags: u32, pub own_job_hresult: i32,
        pub projection_rejections: u64, pub projection_bits: u32,
        pub show_result: u8, pub phase: &'static str, pub hresult: i32, pub source_refusal: u8,
        pub tail_hresult: i32, pub restore_hresult: i32,
        pub popup_requests:u64,pub popup_jobs:u64,pub popup_stage:u8,pub popup_hresult:i32,
        pub popup_property_vt:i32,pub popup_pattern_hresult:i32,pub popup_pattern_present:u8,
    }
    pub fn diagnostics() -> Diagnostics {
        let (spawn_phase, own_job, own_job_flags, own_job_hresult) = crate::preview_process::diagnostics();
        Diagnostics { eligibility: GATES.get(ELIGIBILITY.load(Ordering::Relaxed) as usize).copied().unwrap_or("invalid"),
            show_gate: GATES.get(SHOW_GATE.load(Ordering::Relaxed) as usize).copied().unwrap_or("invalid"),
            hook_ready: HOOK_READY.load(Ordering::Relaxed), helper_ready: HELPER_READY.load(Ordering::Relaxed),
            spawn_error: SPAWN_ERROR.load(Ordering::Relaxed), show_calls: SHOW_CALLS.load(Ordering::Relaxed),
            spawn_phase, own_job, own_job_flags, own_job_hresult,
            rpc_show_calls: RPC_SHOW_CALLS.load(Ordering::Relaxed), parent_phase: PARENT_PHASES.get(PARENT_PHASE.load(Ordering::Relaxed) as usize).copied().unwrap_or("invalid"),
            projection_rejections: PROJECTION_REJECTIONS.load(Ordering::Relaxed), projection_bits: PROJECTION_BITS.load(Ordering::Relaxed), show_result: SHOW_RESULT.load(Ordering::Relaxed),
            phase: PHASES.get(SHOW_PHASE.load(Ordering::Relaxed) as usize).copied().unwrap_or("invalid"),
            hresult: SHOW_HRESULT.load(Ordering::Relaxed), source_refusal: SHOW_SOURCE_REFUSAL.load(Ordering::Relaxed),
            tail_hresult: TAIL_HRESULT.load(Ordering::Relaxed), restore_hresult: RESTORE_HRESULT.load(Ordering::Relaxed),
            popup_requests:POPUP_REQUESTS.load(Ordering::Relaxed),popup_jobs:POPUP_JOBS.load(Ordering::Relaxed),
            popup_stage:POPUP_STAGE.load(Ordering::Relaxed),popup_hresult:POPUP_HRESULT.load(Ordering::Relaxed),
            popup_property_vt:POPUP_PROPERTY_VT.load(Ordering::Relaxed),popup_pattern_hresult:POPUP_PATTERN_HRESULT.load(Ordering::Relaxed),popup_pattern_present:POPUP_PATTERN_PRESENT.load(Ordering::Relaxed) }
    }
    pub fn reset_diagnostics() {
        phase(Phase::None);
        ELIGIBILITY.store(0, Ordering::Relaxed); SHOW_GATE.store(0, Ordering::Relaxed);
        HOOK_READY.store(false, Ordering::Relaxed); HELPER_READY.store(false, Ordering::Relaxed);
        SPAWN_ERROR.store(0, Ordering::Relaxed); SHOW_CALLS.store(0, Ordering::Relaxed); RPC_SHOW_CALLS.store(0, Ordering::Relaxed);
        PARENT_PHASE.store(0, Ordering::Relaxed); PROJECTION_REJECTIONS.store(0, Ordering::Relaxed); PROJECTION_BITS.store(0, Ordering::Relaxed);
        SHOW_RESULT.store(255, Ordering::Relaxed); SHOW_PHASE.store(0, Ordering::Relaxed);
        SHOW_HRESULT.store(NOT_CALLED, Ordering::Relaxed); SHOW_SOURCE_REFUSAL.store(0, Ordering::Relaxed);
        TAIL_HRESULT.store(NOT_CALLED, Ordering::Relaxed); RESTORE_HRESULT.store(NOT_CALLED, Ordering::Relaxed);
        POPUP_REQUESTS.store(0,Ordering::Relaxed);POPUP_JOBS.store(0,Ordering::Relaxed);POPUP_STAGE.store(0,Ordering::Relaxed);POPUP_HRESULT.store(NOT_CALLED,Ordering::Relaxed);
        POPUP_PROPERTY_VT.store(-1,Ordering::Relaxed);POPUP_PATTERN_HRESULT.store(NOT_CALLED,Ordering::Relaxed);POPUP_PATTERN_PRESENT.store(2,Ordering::Relaxed);
    }
    pub fn observe_hook_ready(ready: bool) { HOOK_READY.store(ready, Ordering::Relaxed); }
    fn phase(value: Phase) { PHASE.store(value as u8, Ordering::Relaxed); }
    pub type Acknowledge = Arc<dyn Fn(bool) + Send + Sync>;
    pub type Staged = Arc<dyn Fn() -> bool + Send + Sync>;
    pub type ClearPoll = Arc<dyn Fn() -> Option<bool> + Send + Sync>;
    pub type BeforeClear = Arc<dyn Fn() -> ClearPoll + Send + Sync>;

    struct RecoveryClick {sequence:u64,x:i32,y:i32,until:u64}
    struct Shared {
        epoch: AtomicU64,
        active: AtomicBool,
        cleanup_transitions: CleanupTransitions,
        clearing: AtomicBool,
        available: AtomicBool,
        cancelled_source: Mutex<Option<(writepilot_field::Target, String, PreviewKind)>>,
        pid: AtomicU32,
        source:Mutex<Option<writepilot_field::Target>>,
        projections: Mutex<Vec<Projection>>,
        kind: AtomicU8,
        reservation_geometry: Mutex<Option<(writepilot_field::Target, String, ReservationGeometry)>>,
        before_clear: Mutex<Option<BeforeClear>>,
        retained_phase: AtomicU8,
        retained_busy: AtomicBool,
        retained_changed: AtomicBool,
        retained_latency_ms: AtomicU64,
        recovery:Mutex<Option<RecoveryClick>>,
        focus_invalidated:AtomicBool,
        hook:Mutex<Weak<Hook>>,
        retirement:super::retention::Retirement,
    }

    impl Shared {
        fn set_cleanup_unconfirmed(&self, unconfirmed: bool) -> bool {
            self.cleanup_transitions.set_unconfirmed(unconfirmed)
        }

        fn deactivate(&self) {
            self.active.store(false, Ordering::Release);
            self.set_cleanup_unconfirmed(false);
        }
    }

    #[derive(Clone)]
    pub struct Controller {
        tx: mpsc::Sender<Job>,
        state: Arc<Shared>,
    }

    enum Job {
        Show {
            kind: PreviewKind,
            epoch: u64,
            target: writepilot_field::Target,
            before: String,
            text: String,
            staged: Staged,
            ack: Acknowledge,
            hook_owner:Arc<Hook>,
        },
        Clear,
        Retained { changed: bool },
        Recover {sequence:u64,x:i32,y:i32},
        DismissPopup {window:isize,pid:u32,epoch:u64},
        Accept {
            target: writepilot_field::Target,
            before: String,
            text: String,
            hook: Arc<Hook>,
            lease: AcceptLease,
            cancel: AcceptCancellation,
            result: mpsc::Sender<AcceptOutcome>,
        },
        Stop(mpsc::Sender<bool>),
        Flush(mpsc::Sender<bool>),
    }

    struct Owned {
        target: writepilot_field::Target,
        doc: ITextDocument,
        range: ITextRange,
        font: ITextFont,
        original: String,
        suffix: String,
        start: i32,
        saved: bool,
    }

    fn eligibility_kind(reading: &writepilot_field::Reading, kind: PreviewKind) -> u8 {
        let f = &reading.field;
        if !ENTRYPOINT_REGISTERED.load(Ordering::Acquire) { 2 }
            else if !f.readable { 3 } else if f.read_only { 4 } else if f.password { 5 }
            else if f.composing { 6 } else if f.has_selection { 7 } else if !f.after.is_empty() { 8 }
            else if f.before.is_empty() { 9 } else if f.before.chars().count() > LIMIT { 10 }
            else if match kind { PreviewKind::Native => !native_window(&reading.target,true),
                PreviewKind::Reservation => !super::reservation::eligible(reading) } { 11 } else { 1 }
    }
    fn eligibility(reading: &writepilot_field::Reading) -> u8 { eligibility_kind(reading,PreviewKind::Native) }
    pub fn supported(reading: &writepilot_field::Reading) -> bool {
        let code = eligibility(reading);
        ELIGIBILITY.store(code, Ordering::Relaxed);
        code == 1
    }
    pub fn reservation_supported(reading: &writepilot_field::Reading) -> bool {
        eligibility_kind(reading,PreviewKind::Reservation) == 1
    }

    fn native_window(target: &writepilot_field::Target, focused: bool) -> bool {
        unsafe {
            let hwnd = HWND(target.focus as *mut _);
            if !IsWindow(Some(hwnd)).as_bool() {
                return false;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let mut name = [0u16; 64];
            let n = GetClassNameW(hwnd, &mut name).max(0) as usize;
            let name = String::from_utf16_lossy(&name[..n]);
            let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
            if pid != target.pid
                || !(name.eq_ignore_ascii_case("RichEdit20W")
                    || name.eq_ignore_ascii_case("RICHEDIT50W"))
                || style
                    & (ES_PASSWORD as u32
                        | ES_READONLY as u32
                        | ES_AUTOHSCROLL as u32
                        | WS_HSCROLL.0)
                    != 0
                || style & ES_MULTILINE as u32 == 0
            {
                return false;
            }
            if !focused {
                return true;
            }
            if GetForegroundWindow().0 as isize != target.foreground {
                return false;
            }
            let tid = GetWindowThreadProcessId(GetForegroundWindow(), None);
            let mut gui = GUITHREADINFO {
                cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            GetGUIThreadInfo(tid, &mut gui).is_ok() && gui.hwndFocus == hwnd
        }
    }

    fn mouse_buttons_up() -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::*;
        (1..=254).all(|key| (unsafe { GetAsyncKeyState(key) }) >= 0)
    }

    type NativeResult<T> = Result<T, InputError>;
    fn unavailable() -> InputError {
        InputError::TargetCheckUnavailable("native draft state could not be verified".into())
    }
    fn native<T>(result: windows::core::Result<T>) -> NativeResult<T> {
        result.map_err(|error| { NATIVE_HRESULT.store(error.code().0, Ordering::Relaxed); unavailable() })
    }

    fn scroll(range: &ITextRange, value: i32, tail: bool) -> NativeResult<()> {
        // Keep the wrapper's exact HRESULT.ok semantics; observe S_FALSE=1 without
        // treating it as a behavioural change or assuming that scrolling occurred.
        let result = unsafe { (Interface::vtable(range).ScrollIntoView)(Interface::as_raw(range), value) };
        if tail { TAIL_HRESULT.store(result.0, Ordering::Relaxed); }
        else { RESTORE_HRESULT.store(result.0, Ordering::Relaxed); }
        native(result.ok())
    }

    /// One page and one generation per accepting key; no text is stored here.
    /// Both processes contend on the same aligned atomic immediately before edit.
    struct Permit {
        handle: HANDLE,
        view: MEMORY_MAPPED_VIEW_ADDRESS,
    }
    unsafe impl Send for Permit {}
    unsafe impl Sync for Permit {}
    impl Permit {
        fn create() -> NativeResult<Arc<Self>> {
            unsafe {
                let handle = native(CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    None,
                    PAGE_READWRITE,
                    0,
                    4096,
                    windows::core::PCWSTR::null(),
                ))?;
                let permit = Arc::new(Self::open(handle)?);
                permit.state().store(0, Ordering::Release);
                Ok(permit)
            }
        }
        fn duplicate(&self, child: &crate::preview_process::Handle) -> NativeResult<u64> {
            let mut duplicate = HANDLE::default();
            native(unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    self.handle,
                    child.0,
                    &mut duplicate,
                    0,
                    false,
                    DUPLICATE_SAME_ACCESS,
                )
            })?;
            Ok(duplicate.0 as usize as u64)
        }
        fn open(handle: HANDLE) -> NativeResult<Self> {
            let view = unsafe { MapViewOfFile(handle, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, 4096) };
            if view.Value.is_null() {
                let _ = unsafe { CloseHandle(handle) };
                return Err(unavailable());
            }
            Ok(Self { handle, view })
        }
        fn state(&self) -> &AtomicU32 {
            unsafe { &*(self.view.Value as *const AtomicU32) }
        }
        fn revoke(&self) {
            self.state().fetch_or(1, Ordering::AcqRel);
        }
        fn claim(&self, deadline: u64) -> bool {
            (unsafe { GetTickCount64() }) < deadline
                && self
                    .state()
                    .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
        }
    }
    impl Drop for Permit {
        fn drop(&mut self) {
            unsafe {
                let _ = UnmapViewOfFile(self.view);
                let _ = CloseHandle(self.handle);
            }
        }
    }

    struct Frozen<'a>(&'a ITextDocument);
    impl<'a> Frozen<'a> {
        fn new(doc: &'a ITextDocument) -> NativeResult<Self> {
            native(unsafe { doc.Freeze() })?;
            Ok(Self(doc))
        }
    }
    impl Drop for Frozen<'_> {
        fn drop(&mut self) {
            let _ = unsafe { self.0.Unfreeze() };
        }
    }
    struct UndoSuspended<'a> {
        doc: &'a ITextDocument,
        active: bool,
    }
    impl<'a> UndoSuspended<'a> {
        fn new(doc: &'a ITextDocument) -> NativeResult<Self> {
            native(unsafe { doc.Undo(tomSuspend.0) })?;
            Ok(Self { doc, active: true })
        }
        fn finish(mut self) -> NativeResult<()> {
            self.active = false;
            native(unsafe { self.doc.Undo(tomResume.0) }).map(|_| ())
        }
    }
    impl Drop for UndoSuspended<'_> {
        fn drop(&mut self) {
            if self.active {
                let _ = unsafe { self.doc.Undo(tomResume.0) };
            }
        }
    }
    struct EditCollection<'a>(&'a ITextDocument);
    impl<'a> EditCollection<'a> {
        fn new(doc: &'a ITextDocument) -> NativeResult<Self> {
            native(unsafe { doc.BeginEditCollection() })?;
            Ok(Self(doc))
        }
    }
    impl Drop for EditCollection<'_> {
        fn drop(&mut self) {
            let _ = unsafe { self.0.EndEditCollection() };
        }
    }

    fn document_text(doc: &ITextDocument) -> NativeResult<String> {
        unsafe {
            let all = native(doc.Range(0, 0))?;
            let len = native(all.GetStoryLength())?;
            if len <= 0 || len as usize > LIMIT * 4 {
                return Err(unavailable());
            }
            // RichEdit's final paragraph marker is structural, outside the editable
            // document. A real trailing newline remains inside this exact range.
            native(all.SetRange(0, len - 1))?;
            native(all.GetText()).map(|t| canonical(&t.to_string()))
        }
    }

    fn caret(doc: &ITextDocument, expected: i32) -> NativeResult<()> {
        unsafe {
            let s = native(doc.GetSelection())?;
            if native(s.GetStart())? != expected || native(s.GetEnd())? != expected {
                return Err(InputError::TargetChanged("native draft caret changed"));
            }
        }
        Ok(())
    }

    impl Owned {
        fn verify(&self, focused: bool, require_caret: bool) -> NativeResult<()> {
            if !native_window(&self.target, focused) {
                return Err(InputError::TargetChanged("native draft window changed"));
            }
            if document_text(&self.doc)? != format!("{}{}", self.original, self.suffix) {
                return Err(InputError::TargetChanged("native draft document changed"));
            }
            unsafe {
                if native(self.range.GetStart())? != self.start
                    || native(self.range.GetEnd())?
                        != self.start + self.suffix.encode_utf16().count() as i32
                    || canonical(&native(self.range.GetText())?.to_string()) != self.suffix
                {
                    return Err(InputError::TargetChanged(
                        "native draft owned range changed",
                    ));
                }
            }
            if require_caret {
                caret(&self.doc, self.start)?;
            }
            Ok(())
        }

        fn remove(&self) -> NativeResult<()> {
            if native_window(&self.target, false) && document_text(&self.doc)? == self.original {
                return Ok(()); // insertion was rejected, or exact draft is already gone
            }
            // Focus may already have moved. The retained native range still belongs
            // to the old document; never re-resolve a range from the new focus.
            self.verify(false, false)?;
            unsafe {
                let selection = native(self.doc.GetSelection())?;
                let (s, e) = (native(selection.GetStart())?, native(selection.GetEnd())?);
                let end = self.start + self.suffix.encode_utf16().count() as i32;
                // Preserve a changed selection outside the temporary suffix exactly.
                let project = |p: i32| {
                    if p <= self.start {
                        p
                    } else if p >= end {
                        p - (end - self.start)
                    } else {
                        self.start
                    }
                };
                let restore_caret = s == e && project(s) == self.start;
                let mutation = {
                    let _frozen = Frozen::new(&self.doc)?;
                    let undo = UndoSuspended::new(&self.doc)?;
                    let result = (|| {
                        native(self.range.SetText(&BSTR::new()))?;
                        if document_text(&self.doc)? != self.original { return Err(unavailable()); }
                        native(selection.SetRange(project(s), project(e)))?;
                        if restore_caret {
                            native(selection.GetFont())
                                .and_then(|f| native(f.SetDuplicate(&self.font)))?;
                        }
                        if self.saved { native(self.doc.SetSaved(tomTrue))?; }
                        Ok(())
                    })();
                    let resume = undo.finish();
                    result.and(resume)
                }; // Unfreeze completes before TOM is allowed to scroll.
                mutation?;
                if restore_caret {
                    if !native_window(&self.target, false) || document_text(&self.doc)? != self.original {
                        return Err(unavailable());
                    }
                    caret(&self.doc, self.start)?;
                    scroll(&selection, tomStart.0, false)?;
                    caret(&self.doc, self.start)?;
                }
                Ok(())
            }
        }
    }

    impl Controller {
        pub fn start() -> Self {
            let (tx, rx) = mpsc::channel();
            let state = Arc::new(Shared {
                epoch: AtomicU64::new(0),
                active: AtomicBool::new(false),
                cleanup_transitions: CleanupTransitions::new(),
                clearing: AtomicBool::new(false),
                available: AtomicBool::new(false),
                projections: Mutex::new(Vec::new()),
                cancelled_source: Mutex::new(None),
                pid: AtomicU32::new(0),source:Mutex::new(None),
                kind: AtomicU8::new(0),
                reservation_geometry: Mutex::new(None),
                before_clear: Mutex::new(None),
                retained_phase: AtomicU8::new(0), retained_busy:AtomicBool::new(false),
                retained_changed:AtomicBool::new(false),retained_latency_ms:AtomicU64::new(0),recovery:Mutex::new(None),focus_invalidated:AtomicBool::new(false),hook:Mutex::new(Weak::new()),retirement:super::retention::Retirement::default(),
            });
            let shared = state.clone();
            std::thread::Builder::new()
                .name("writepilot-native-draft".into())
                .spawn(move || worker(rx, shared))
                .expect("native draft worker");
            Self { tx, state }
        }

        pub fn bind_hook(&self,hook:&Arc<Hook>)->bool {
            if self.state.active.load(Ordering::Acquire) || !hook.owns_capture(){return false;}
            *self.state.hook.lock().unwrap_or_else(|e|e.into_inner())=Arc::downgrade(hook);true
        }
        pub fn show(
            &self,
            reading: &writepilot_field::Reading,
            text: &str,
            staged: Staged,
            ack: Acknowledge,
        ) -> bool {
            self.show_kind(reading,text,PreviewKind::Native,staged,ack)
        }
        pub fn reserve(&self, reading: &writepilot_field::Reading, additional_lines: u8,
            staged: Staged, ready: Acknowledge) -> bool {
            if !(1..=16).contains(&additional_lines) { return false; }
            self.show_kind(reading,&"\n\u{a0}".repeat(additional_lines as usize),PreviewKind::Reservation,staged,ready)
        }
        pub fn set_before_clear(&self, callback:Option<BeforeClear>) {
            *self.state.before_clear.lock().unwrap_or_else(|e|e.into_inner())=callback;
        }
        pub fn kind(&self) -> Option<PreviewKind> {
            if !self.state.active.load(Ordering::Acquire) { return None; }
            match self.state.kind.load(Ordering::Acquire) { 1=>Some(PreviewKind::Native),2=>Some(PreviewKind::Reservation),_=>None }
        }
        pub fn blocks_presentation(&self,reading:&writepilot_field::Reading)->bool {
            if self.state.kind.load(Ordering::Acquire)==2 && self.state.clearing.load(Ordering::Acquire) {return true;}
            self.state.cancelled_source.lock().unwrap_or_else(|e|e.into_inner()).as_ref()
                .is_some_and(|(target,before,kind)|*kind==PreviewKind::Reservation && *target==reading.target && *before==canonical(&reading.field.before))
        }
        pub fn retained_busy(&self)->bool { self.state.retained_busy.load(Ordering::Acquire) }
        pub fn take_retained_change(&self)->bool {self.state.retained_changed.swap(false,Ordering::AcqRel)}
        pub fn retained_latency_ms(&self)->u64 {self.state.retained_latency_ms.load(Ordering::Acquire)}
        pub fn reservation_geometry(&self, target:&writepilot_field::Target, before:&str) -> Option<ReservationGeometry> {
            if self.kind() != Some(PreviewKind::Reservation) || self.state.clearing.load(Ordering::Acquire) { return None; }
            self.state.reservation_geometry.lock().unwrap_or_else(|e|e.into_inner()).as_ref()
                .filter(|(t,b,_)|t==target && *b==canonical(before)).map(|(_,_,g)|g.clone())
        }
        fn show_kind(&self, reading:&writepilot_field::Reading, text:&str, kind:PreviewKind, staged:Staged, ack:Acknowledge) -> bool {
            SHOW_CALLS.fetch_add(1, Ordering::Relaxed);
            let gate = if !self.state.available.load(Ordering::Acquire) { 12 }
                else {
                    let code = eligibility_kind(reading,kind);
                    ELIGIBILITY.store(code, Ordering::Relaxed); // observation only
                    if code != 1 { code }
                    else if self.state.clearing.load(Ordering::Acquire) { 13 }
                    else if text.is_empty() || text.chars().count() > 1000 || text.contains('\0') { 14 }
                    else { 1 }
                };
            SHOW_GATE.store(gate, Ordering::Relaxed);
            if gate != 1 {
                return false;
            }
            if self
                .state
                .cancelled_source
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
                .is_some_and(|(t, before, _)| {
                    *t == reading.target && *before == canonical(&reading.field.before)
                })
            {
                SHOW_GATE.store(15, Ordering::Relaxed);
                return false;
            }
            let Some(hook_owner) = self.state.hook.lock().unwrap_or_else(|e| e.into_inner())
                .upgrade().filter(|hook| hook.owns_draft_capture())
            else {
                return false;
            };
            {
                let mut source=self.state.source.lock().unwrap_or_else(|e|e.into_inner());
                if self.state.active.load(Ordering::Acquire) && source.as_ref()!=Some(&reading.target){
                    drop(source);self.request_clear();return false;
                }
                *source=Some(reading.target.clone());
            }
            let epoch = self.state.epoch.fetch_add(1, Ordering::AcqRel) + 1;
            self.state.pid.store(reading.target.pid, Ordering::Release);
            self.state.kind.store(match kind { PreviewKind::Native=>1,PreviewKind::Reservation=>2 },Ordering::Release);
            *self.state.reservation_geometry.lock().unwrap_or_else(|e|e.into_inner())=None;
            self.state.retained_phase.store(0,Ordering::Release);
            self.state.retained_busy.store(false,Ordering::Release);
            self.state.active.store(true, Ordering::Release);
            PARENT_PHASE.store(1, Ordering::Relaxed);
            let sent = self
                .tx
                .send(Job::Show {
                    kind,
                    epoch,
                    target: reading.target.clone(),
                    before: canonical(&reading.field.before),
                    text: canonical(text),
                    staged,
                    ack,
                    hook_owner,
                })
                .is_ok();
            if !sent {
                self.state.deactivate();
            }
            sent
        }

        pub fn project(&self, reading: &mut writepilot_field::Reading) -> bool {
            let projections = self
                .state
                .projections
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            // Newest matching draft wins. Closed records only strip readings taken
            // during that exact transaction, never later user-authored lookalikes.
            let mut applies = false;
            for p in projections.iter().rev() {
                if !p.applies(reading) {
                    continue;
                }
                applies = true;
                let mut projected = reading.clone();
                if p.project(&mut projected) {
                    *reading = projected;
                    return true;
                }
            }
            if applies {
                PROJECTION_REJECTIONS.fetch_add(1, Ordering::Relaxed);
                if let Some(p) = projections.iter().rev().find(|p| p.applies(reading)) {
                    let f = &reading.field;
                    let bits = u32::from(f.readable) | (u32::from(f.read_only) << 1)
                        | (u32::from(f.password) << 2) | (u32::from(f.composing) << 3)
                        | (u32::from(f.has_selection) << 4) | (u32::from(canonical(&f.before) == canonical(&p.before)) << 5)
                        | (u32::from(canonical(&f.after) == p.suffix) << 6) | (u32::from(f.after.is_empty()) << 7);
                    PROJECTION_BITS.store(bits, Ordering::Relaxed);
                }
            }
            !applies
        }

        pub fn accept(
            &self,
            target: &writepilot_field::Target,
            before: &str,
            text: &str,
            hook: Arc<Hook>,
            lease: AcceptLease,
            cancel: AcceptCancellation,
        ) -> Option<AcceptOutcome> {
            if !self.state.active.load(Ordering::Acquire) {
                return None;
            }
            let (tx, rx) = mpsc::channel();
            if self
                .tx
                .send(Job::Accept {
                    target: target.clone(),
                    before: canonical(before),
                    text: text.into(),
                    hook,
                    lease,
                    cancel: cancel.clone(),
                    result: tx,
                })
                .is_err()
            {
                return Some(AcceptOutcome::refused(unavailable()));
            }
            Some(rx.recv_timeout(Duration::from_secs(3)).unwrap_or_else(|_| {
                cancel.cancel();
                AcceptOutcome {
                    mutation: MutationRisk::Possible,
                    result: Err(InputError::KeyboardDelayExpired),
                }
            }))
        }

        pub fn stop(&self) -> bool {
            self.state.available.store(false,Ordering::Release);
            if self.state.active.load(Ordering::Acquire){self.state.retirement.begin();}
            self.request_clear();
            let (tx, rx) = mpsc::channel();
            self.tx.send(Job::Stop(tx)).is_ok()
                && rx.recv_timeout(Duration::from_secs(3)) == Ok(true)
        }

        pub fn clear_wait(&self) -> bool {
            if !self.state.active.load(Ordering::Acquire) {
                return true;
            }
            self.request_clear();
            let (tx, rx) = mpsc::channel();
            self.tx.send(Job::Flush(tx)).is_ok()
                && rx.recv_timeout(Duration::from_secs(3)) == Ok(true)
        }
    }

    impl InputBarrier for Controller {
        fn active(&self) -> bool {
            self.state.active.load(Ordering::Acquire)
        }
        fn clearing(&self) -> bool {
            self.state.clearing.load(Ordering::Acquire)
        }
        fn cleanup_transitions(&self) -> u64 {
            self.state.cleanup_transitions.get()
        }
        fn hold_modifiers(&self)->bool { self.state.kind.load(Ordering::Acquire)==2 }
        fn blocks(&self, _foreground: isize, _focus: isize, pid: u32) -> bool {
            // A Send command can live in a sibling field, popup or toolbar of the
            // same host process. Other applications remain completely usable.
            self.active() && pid == self.state.pid.load(Ordering::Acquire)
        }
        fn retain_input(&self)->bool {
            if self.kind()!=Some(PreviewKind::Reservation) || self.clearing(){return false;}
            self.state.retained_busy.store(true,Ordering::Release);
            if self.state.retained_phase.compare_exchange(0,2,Ordering::AcqRel,Ordering::Acquire).is_ok()
                && self.tx.send(Job::Retained{changed:false}).is_err(){self.request_clear();return false;}
            true
        }
        fn retained_permit(&self,changing:bool)->bool {
            if self.kind()!=Some(PreviewKind::Reservation) || self.clearing(){return false;}
            if changing {self.state.retained_phase.compare_exchange(1,3,Ordering::AcqRel,Ordering::Acquire).is_ok()}
            else {self.state.retained_phase.load(Ordering::Acquire)==1}
        }
        fn retained_delivered(&self,changing:bool) {
            if changing && self.tx.send(Job::Retained{changed:true}).is_err(){self.request_clear();}
        }
        fn retained_idle(&self) {
            // A pending changing down must first be observed, even when its keyup
            // has not arrived yet. The worker wake will return here after that.
            if self.state.retained_phase.compare_exchange(1,0,Ordering::AcqRel,Ordering::Acquire).is_ok(){
                self.state.retained_busy.store(false,Ordering::Release);
                self.state.retained_changed.store(true,Ordering::Release);
            }
        }
        fn request_recovery_click(&self,sequence:u64,x:i32,y:i32) {
            if self.kind()==Some(PreviewKind::Reservation) && self.clearing(){let _=self.tx.send(Job::Recover{sequence,x,y});}
        }
        fn take_recovery_click(&self,sequence:u64,x:i32,y:i32)->bool {
            let mut permit=self.state.recovery.lock().unwrap_or_else(|e|e.into_inner());
            let allowed=permit.as_ref().is_some_and(|p|p.sequence==sequence && p.x==x && p.y==y && writepilot_hook::now_ms()<=p.until)
                && self.kind()==Some(PreviewKind::Reservation) && self.clearing();
            if allowed {permit.take();}allowed
        }
        fn request_popup_dismiss(&self,window:isize,pid:u32) {
            POPUP_REQUESTS.fetch_add(1,Ordering::Relaxed);POPUP_STAGE.store(1,Ordering::Relaxed);
            if self.kind()==Some(PreviewKind::Reservation) && self.clearing() && pid==self.state.pid.load(Ordering::Acquire){
                POPUP_STAGE.store(2,Ordering::Relaxed);
                let _=self.tx.send(Job::DismissPopup{window,pid,epoch:self.state.epoch.load(Ordering::Acquire)});
            }
        }
        fn take_focus_invalidation(&self)->bool {self.state.focus_invalidated.swap(false,Ordering::AcqRel)}
        fn request_clear(&self) {
            if !self.active() || self.state.clearing.swap(true, Ordering::AcqRel) {
                return;
            }
            self.state.epoch.fetch_add(1, Ordering::AcqRel);
            let _ = self.tx.send(Job::Clear);
        }
    }

    fn closed(state: &Shared) {
        let mut p = state.projections.lock().unwrap_or_else(|e| e.into_inner());
        for p in p.iter_mut().filter(|p| p.until_ms.is_none()) {
            p.until_ms = Some(writepilot_hook::now_ms());
        }
        if p.len() > 8 {
            let remove = p.len() - 8;
            p.drain(..remove);
        }
    }

    fn make(target: writepilot_field::Target, before: String, text: String) -> NativeResult<Owned> {
        phase(Phase::Window);
        if !native_window(&target, true) {
            return Err(unavailable());
        }
        phase(Phase::InputIdle);
        if !mouse_buttons_up() {
            return Err(unavailable());
        }
        // Fresh UIA identity/password verification precedes native access. No fallback
        // to an unverified window or to key-derived context.
        phase(Phase::UiaSource);
        crate::windows_impl::preview_source(&target, &before).map_err(|refusal| {
            SOURCE_REFUSAL.store(match refusal { crate::Refusal::FieldUnavailable(_) => 1,
                crate::Refusal::TargetChanged(_) => 2, _ => 3 }, Ordering::Relaxed);
            unavailable()
        })?;
        unsafe {
            phase(Phase::NativeObject);
            let mut raw = std::ptr::null_mut();
            native(AccessibleObjectFromWindow(
                HWND(target.focus as *mut _),
                OBJID_NATIVEOM.0 as u32,
                &ITextDocument::IID,
                &mut raw,
            ))?;
            if raw.is_null() {
                return Err(unavailable());
            }
            let doc = ITextDocument::from_raw(raw);
            phase(Phase::Document);
            if document_text(&doc)? != before {
                return Err(unavailable());
            }
            let start = before.encode_utf16().count() as i32;
            phase(Phase::Caret);
            caret(&doc, start)?;
            phase(Phase::Font);
            let point = native(doc.Range(start, start))?;
            let font = native(native(point.GetFont())?.GetDuplicate())?;
            if native(font.GetProtected())? != 0 {
                return Err(unavailable());
            }
            let saved = native(doc.GetSaved())? == tomTrue.0;
            let range = native(doc.Range(start, start))?;
            let owned = Owned {
                target,
                doc,
                range,
                font,
                original: before,
                suffix: text,
                start,
                saved,
            };
            Ok(owned)
        }
    }

    fn insert(o: &Owned) -> NativeResult<()> {
        phase(Phase::Window);
        if !native_window(&o.target, true) { return Err(unavailable()); }
        phase(Phase::InputIdle);
        if !mouse_buttons_up() { return Err(unavailable()); }
        phase(Phase::Document);
        if document_text(&o.doc)? != o.original {
            return Err(unavailable());
        }
        phase(Phase::Caret);
        caret(&o.doc, o.start)?;
        let mutation = unsafe {
            phase(Phase::Freeze);
            let _frozen = Frozen::new(&o.doc)?;
            phase(Phase::Undo);
            let undo = UndoSuspended::new(&o.doc)?;
            let result = (|| {
                phase(Phase::Text);
                native(o.range.SetText(&BSTR::from(o.suffix.replace('\n', "\r"))))?;
                phase(Phase::Range);
                native(
                    o.range
                        .SetRange(o.start, o.start + o.suffix.encode_utf16().count() as i32),
                )?;
                phase(Phase::Grey);
                native(native(o.range.GetFont())?.SetForeColor(GREY))?;
                phase(Phase::Selection);
                let selection = native(o.doc.GetSelection())?;
                native(selection.SetRange(o.start, o.start))?;
                native(native(selection.GetFont())?.SetDuplicate(&o.font))?;
                phase(Phase::Saved);
                if o.saved {
                    native(o.doc.SetSaved(tomTrue))?;
                }
                Ok(())
            })();
            let failed_phase = PHASE.load(Ordering::Relaxed);
            let failed_hresult = NATIVE_HRESULT.load(Ordering::Relaxed);
            phase(Phase::ResumeUndo);
            let resume = undo.finish();
            if result.is_err() {
                PHASE.store(failed_phase, Ordering::Relaxed);
                NATIVE_HRESULT.store(failed_hresult, Ordering::Relaxed);
            }
            result.and(resume)
        }; // The undo and Freeze guards must end before ScrollIntoView.
        mutation?;
        phase(Phase::Verify);
        o.verify(true, true)?;
        // Keep the real caret before the draft; only the native viewport moves.
        phase(Phase::ScrollTail);
        scroll(&o.range, tomEnd.0, true)?;
        phase(Phase::Verify);
        o.verify(true, true)?;
        phase(Phase::Color);
        let font = native(unsafe { o.range.GetFont() })?;
        if native(unsafe { font.GetForeColor() })? != GREY {
            return Err(unavailable());
        }
        Ok(())
    }

    struct RemoteOwned {
        kind: PreviewKind,
        target: writepilot_field::Target,
        before: String,
        ack: Acknowledge,
    }

    const HELPER: &str = "--writepilot-native-preview-guardian";
    struct Bridge {
        child: crate::preview_process::Handle,
        input: File,
        output: File,
        reservation_geometry: Option<ReservationGeometry>,
        focus_moved:bool,
    }
    impl Bridge {
        fn start() -> std::io::Result<Self> {
            if !ENTRYPOINT_REGISTERED.load(Ordering::Acquire) {
                return Err(std::io::Error::other("guardian entrypoint unavailable"));
            }
            let (child, input, output) = crate::preview_process::spawn(HELPER)?;
            Ok(Self {
                child,
                input,
                output,
                reservation_geometry: None,focus_moved:false,
            })
        }
        fn dismiss_popup(&mut self,window:isize,pid:u32)->NativeResult<bool> {
            let mut request=vec![9];request.extend_from_slice(&(window as i64).to_le_bytes());request.extend_from_slice(&pid.to_le_bytes());
            write_frame(&mut self.input,&request).map_err(|_|unavailable())?;
            let reply=read_frame(&mut self.output).map_err(|_|unavailable())?;
            if reply.len()!=24{return Err(unavailable());}
            POPUP_STAGE.store(reply[6],Ordering::Relaxed);POPUP_HRESULT.store(i32::from_le_bytes(reply[2..6].try_into().unwrap()),Ordering::Relaxed);
            POPUP_PROPERTY_VT.store(i32::from_le_bytes(reply[15..19].try_into().unwrap()),Ordering::Relaxed);
            POPUP_PATTERN_HRESULT.store(i32::from_le_bytes(reply[19..23].try_into().unwrap()),Ordering::Relaxed);POPUP_PATTERN_PRESENT.store(reply[23],Ordering::Relaxed);
            Ok(reply[0]==1)
        }
        fn recoverable(&mut self,x:i32,y:i32)->NativeResult<bool> {
            let mut request=vec![8];request.extend_from_slice(&x.to_le_bytes());request.extend_from_slice(&y.to_le_bytes());
            write_frame(&mut self.input,&request).map_err(|_|unavailable())?;
            let reply=read_frame(&mut self.output).map_err(|_|unavailable())?;
            if reply.len()<15{return Err(unavailable());}Ok(reply[0]==1)
        }
        fn refresh(&mut self,changed:bool)->NativeResult<(u8,String)> {
            write_frame(&mut self.input,&[7,u8::from(changed)]).map_err(|_|unavailable())?;
            let reply=read_frame(&mut self.output).map_err(|_|unavailable())?;
            if reply.len()<19 || !matches!(reply[0],1|2){return Err(unavailable());}
            let length=u32::from_le_bytes(reply[15..19].try_into().unwrap()) as usize;
            let end=19usize.checked_add(length).ok_or_else(unavailable)?;
            let source=std::str::from_utf8(reply.get(19..end).ok_or_else(unavailable)?).map_err(|_|unavailable())?.to_owned();
            if source.chars().count()>LIMIT{return Err(unavailable());}
            self.reservation_geometry=if reply[0]==1 {Some(decode_reservation_geometry(reply.get(end..).ok_or_else(unavailable)?).ok_or_else(unavailable)?)}else{None};
            Ok((reply[0],source))
        }
        fn call(
            &mut self,
            op: u8,
            target: Option<&writepilot_field::Target>,
            before: &str,
            text: &str,
        ) -> NativeResult<u8> {
            self.call_with_permit(op, target, before, text, None)
        }
        fn call_with_permit(
            &mut self,
            op: u8,
            target: Option<&writepilot_field::Target>,
            before: &str,
            text: &str,
            permit: Option<(u64, u64)>,
        ) -> NativeResult<u8> {
            let mut frame = vec![op];
            if let Some(t) = target {
                frame.extend_from_slice(&(t.foreground as i64).to_le_bytes());
                frame.extend_from_slice(&(t.focus as i64).to_le_bytes());
                frame.extend_from_slice(&t.pid.to_le_bytes());
                frame.extend_from_slice(&t.element.to_le_bytes());
                frame.extend_from_slice(&(t.element_id.len() as u32).to_le_bytes());
                for id in &t.element_id {
                    frame.extend_from_slice(&id.to_le_bytes());
                }
                for value in [before, text] {
                    frame.extend_from_slice(&(value.len() as u32).to_le_bytes());
                    frame.extend_from_slice(value.as_bytes());
                }
            }
            if let Some((handle, deadline)) = permit {
                frame.extend_from_slice(&handle.to_le_bytes());
                frame.extend_from_slice(&deadline.to_le_bytes());
            }
            write_frame(&mut self.input, &frame).map_err(|_| unavailable())?;
            let reply = read_frame(&mut self.output).map_err(|_| unavailable())?;
            if reply.len() < 15 || reply[1] as usize >= PHASES.len() {
                return Err(unavailable());
            }
            if matches!(op,1|6) {
                SHOW_RESULT.store(reply[0], Ordering::Relaxed);
                SHOW_PHASE.store(reply[1], Ordering::Relaxed);
                SHOW_HRESULT.store(i32::from_le_bytes(reply[2..6].try_into().unwrap()), Ordering::Relaxed);
                SHOW_SOURCE_REFUSAL.store(reply[6], Ordering::Relaxed);
                TAIL_HRESULT.store(i32::from_le_bytes(reply[7..11].try_into().unwrap()), Ordering::Relaxed);
            }
            RESTORE_HRESULT.store(i32::from_le_bytes(reply[11..15].try_into().unwrap()), Ordering::Relaxed);
            if matches!(op,2|5){self.focus_moved=reply.get(15)==Some(&1);}
            if op == 6 {
                self.reservation_geometry = decode_reservation_geometry(&reply[15..]);
                if reply[0] == 1 && self.reservation_geometry.is_none() { return Err(unavailable()); }
            }
            Ok(reply[0])
        }
    }

    fn write_frame(writer: &mut impl Write, bytes: &[u8]) -> std::io::Result<()> {
        writer.write_all(&(bytes.len() as u32).to_le_bytes())?;
        writer.write_all(bytes)?;
        writer.flush()
    }
    fn encode_reservation_geometry(g:&ReservationGeometry)->Vec<u8> {
        let mut out=vec![1,g.additional_lines];
        for n in [g.field.left,g.field.top,g.field.right,g.field.bottom,g.native_line_step.unwrap_or(0),g.prefix_lines.len() as i32] {
            out.extend_from_slice(&n.to_le_bytes());
        }
        for r in &g.prefix_lines { for n in [r.left,r.top,r.right,r.bottom] { out.extend_from_slice(&n.to_le_bytes()); } }
        out
    }
    fn decode_reservation_geometry(bytes:&[u8])->Option<ReservationGeometry> {
        if bytes.len()<26 || bytes[0]!=1 || !(1..=16).contains(&bytes[1]) { return None; }
        let mut rest=&bytes[2..];
        let mut integer=|| { let (value,tail)=rest.split_at_checked(4)?; rest=tail; Some(i32::from_le_bytes(value.try_into().ok()?)) };
        let field=writepilot_field::Rect {left:integer()?,top:integer()?,right:integer()?,bottom:integer()?};
        let step=integer()?; let count=integer()?;
        if field.right<=field.left || field.bottom<=field.top || !(0..=256).contains(&count) || !(0..=1000).contains(&step) { return None; }
        let prefix_lines=(0..count).map(|_|Some(writepilot_field::Rect {left:integer()?,top:integer()?,right:integer()?,bottom:integer()?})).collect::<Option<Vec<_>>>()?;
        if !rest.is_empty() { return None; }
        Some(ReservationGeometry {field,prefix_lines,native_line_step:(step>0).then_some(step),additional_lines:bytes[1]})
    }
    fn read_frame(reader: &mut impl Read) -> std::io::Result<Vec<u8>> {
        let mut length = [0; 4];
        reader.read_exact(&mut length)?;
        let length = u32::from_le_bytes(length) as usize;
        if length == 0 || length > 256_000 {
            return Err(std::io::Error::other("invalid guardian packet"));
        }
        let mut packet = vec![0; length];
        reader.read_exact(&mut packet)?;
        Ok(packet)
    }
    fn parse_request(frame: &[u8]) -> Option<(writepilot_field::Target, String, String)> {
        fn take<const N: usize>(frame: &mut &[u8]) -> Option<[u8; N]> {
            let (head, tail) = frame.split_at_checked(N)?;
            *frame = tail;
            head.try_into().ok()
        }
        let mut frame = frame.get(1..)?;
        let foreground = i64::from_le_bytes(take(&mut frame)?) as isize;
        let focus = i64::from_le_bytes(take(&mut frame)?) as isize;
        let pid = u32::from_le_bytes(take(&mut frame)?);
        let element = u64::from_le_bytes(take(&mut frame)?);
        let count = u32::from_le_bytes(take(&mut frame)?) as usize;
        if count > 64 {
            return None;
        }
        let element_id = (0..count)
            .map(|_| take(&mut frame).map(i32::from_le_bytes))
            .collect::<Option<Vec<_>>>()?;
        let mut string = || -> Option<String> {
            let count = u32::from_le_bytes(take(&mut frame)?) as usize;
            let (head, tail) = frame.split_at_checked(count)?;
            frame = tail;
            String::from_utf8(head.to_vec()).ok()
        };
        let before = string()?;
        let text = string()?;
        if !frame.is_empty() || before.chars().count() > LIMIT || text.chars().count() > 1000 {
            return None;
        }
        Some((
            writepilot_field::Target {
                foreground,
                focus,
                pid,
                element,
                element_id,
            },
            before,
            text,
        ))
    }

    /// Must run before an app framework, logging or model startup. The guardian
    /// alone owns TOM. EOF closes an exact retained draft even if the parent died.
    pub fn helper_from_args() -> Option<i32> {
        ENTRYPOINT_REGISTERED.store(true, Ordering::Release);
        if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new(HELPER)) {
            return None;
        }
        // This branch runs before the host's DPI initialization and the executable
        // manifest does not opt into PMV2. Scope native geometry to this guardian
        // thread; the normal parent process keeps its framework's DPI policy.
        use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext,DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
        if unsafe{SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)}.0.is_null(){return Some(2);}
        let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        if !initialized {
            return Some(2);
        }
        let mut owned: Option<Owned> = None;
        let mut reservation: Option<super::reservation::Owned> = None;
        let mut source_destroyed=false;
        let mut input = std::io::stdin().lock();
        let mut output = std::io::stdout().lock();
        while let Ok(frame) = read_frame(&mut input) {
            let mut failure = None;
            let focus_moved=matches!(frame[0],2|5) && reservation.as_ref().is_some_and(|o|o.focus_moved());
            if matches!(frame[0],1|6) {
                phase(Phase::PreviousClear);
                NATIVE_HRESULT.store(NOT_CALLED, Ordering::Relaxed);
                SOURCE_REFUSAL.store(0, Ordering::Relaxed);
                TAIL_HRESULT.store(NOT_CALLED, Ordering::Relaxed);
                RESTORE_HRESULT.store(NOT_CALLED, Ordering::Relaxed);
            }
            let result = match frame[0] {
                1 => {
                    let cleared = owned.as_ref().is_none_or(|o| o.remove().is_ok())
                        && reservation.as_mut().is_none_or(|o|o.remove().is_ok());
                    if cleared {
                        owned.take();
                        reservation.take();
                    }
                    if let Some((target, before, text)) = parse_request(&frame).filter(|_| cleared)
                    {
                        match make(target, before, text) {
                            Ok(o) => {
                                let result = insert(&o).and_then(|_| {
                                    phase(Phase::Paint);
                                    use windows::Win32::Graphics::Gdi::{
                                        RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow,
                                    };
                                    if unsafe {
                                        RedrawWindow(
                                            Some(HWND(o.target.focus as *mut _)),
                                            None,
                                            None,
                                            RDW_INVALIDATE | RDW_UPDATENOW,
                                        )
                                    }
                                    .as_bool()
                                    {
                                        phase(Phase::PaintVerify);
                                        o.verify(true, true)
                                    } else {
                                        Err(unavailable())
                                    }
                                });
                                owned = Some(o);
                                if result.is_ok() {
                                    phase(Phase::Complete);
                                    1
                                } else {
                                    failure = Some((PHASE.load(Ordering::Relaxed), NATIVE_HRESULT.load(Ordering::Relaxed)));
                                    if owned.as_ref().is_some_and(|o| o.remove().is_ok()) {
                                        owned.take();
                                    }
                                    0
                                }
                            }
                            Err(_) => 0,
                        }
                    } else {
                        0
                    }
                }
                6 => {
                    if let Some((target,before,text))=parse_request(&frame) {
                        let lines=text.chars().count()/2;
                        if !(1..=16).contains(&lines) || text!="\n\u{a0}".repeat(lines) {0}
                        else if reservation.as_ref().is_some_and(|o|o.same_source(&target,&before)) {
                            match reservation.as_mut().unwrap().grow(lines as u8){Ok(())=>1,Err(_)=>0}
                        } else {
                            let cleared=owned.as_ref().is_none_or(|o|o.remove().is_ok())
                                && reservation.as_mut().is_none_or(|o|o.remove().is_ok());
                            if !cleared {0} else {
                                owned.take();reservation.take();
                                match super::reservation::Owned::prepare(target,before,lines as u8) {
                                    Ok(mut o)=>{
                                        let result=o.insert();
                                        let (stage,hresult)=super::reservation::diagnostics();
                                        SOURCE_REFUSAL.store(stage,Ordering::Relaxed);NATIVE_HRESULT.store(hresult,Ordering::Relaxed);
                                        reservation=Some(o);
                                        if result.is_ok(){phase(Phase::Complete);1}else{
                                            failure=Some((PHASE.load(Ordering::Relaxed),hresult));
                                            if reservation.as_mut().is_some_and(|o|o.remove().is_ok()){reservation.take();}0
                                        }
                                    },Err(_)=>{
                                        let (stage,hresult)=super::reservation::diagnostics();
                                        SOURCE_REFUSAL.store(stage,Ordering::Relaxed);NATIVE_HRESULT.store(hresult,Ordering::Relaxed);0
                                    }
                                }
                            }
                        }
                    } else {0}
                }
                7 => {
                    if frame.len()!=2 || frame[1]>1 {0}
                    else if let Some(o)=reservation.as_mut(){
                        match o.refresh(frame[1]==1){Ok(true)=>1,Ok(false)=>2,Err(_)=>0}
                    }else{0}
                }
                8 => {
                    if frame.len()!=9 {0}else{
                        let x=i32::from_le_bytes(frame[1..5].try_into().unwrap());
                        let y=i32::from_le_bytes(frame[5..9].try_into().unwrap());
                        u8::from(reservation.as_ref().is_some_and(|o|o.recovery_at(x,y).is_ok()))
                    }
                }
                9 => {
                    if frame.len()!=13 {0}else{
                        let window=i64::from_le_bytes(frame[1..9].try_into().unwrap()) as isize;
                        let pid=u32::from_le_bytes(frame[9..13].try_into().unwrap());
                        let result=u8::from(reservation.as_ref().is_some_and(|o|o.dismiss_popup(window,pid).is_ok()));
                        let (stage,hresult)=super::reservation::diagnostics();
                        SOURCE_REFUSAL.store(stage,Ordering::Relaxed);NATIVE_HRESULT.store(hresult,Ordering::Relaxed);result
                    }
                }
                2 | 5 => {
                    if owned.as_ref().is_some_and(|o|source_gone(&o.target)){owned.take();source_destroyed=true;}
                    if reservation.as_ref().is_some_and(|o|o.host_gone()){reservation.take();source_destroyed=true;}
                    if source_destroyed {SOURCE_REFUSAL.store(30,Ordering::Relaxed);}
                    if owned.as_ref().is_none_or(|o| o.remove().is_ok())
                        && reservation.as_mut().is_none_or(|o|o.remove().is_ok()) {
                        owned.take();
                        reservation.take();
                        1
                    } else {
                        0
                    }
                }
                3 => {
                    if let Some((target, before, _)) = parse_request(&frame) {
                        u8::from(owned.as_ref().is_some_and(|o| {
                            o.target == target
                                && o.original == before
                                && o.verify(true, true).is_ok()
                        }))
                    } else {
                        0
                    }
                }
                4 => {
                    if frame.len() >= 17 {
                        let split = frame.len() - 16;
                        let raw_handle =
                            u64::from_le_bytes(frame[split..split + 8].try_into().unwrap());
                        let deadline = u64::from_le_bytes(frame[split + 8..].try_into().unwrap());
                        if let Ok(permit) = Permit::open(HANDLE(raw_handle as usize as *mut _)) {
                            if let Some((target, before, text)) = parse_request(&frame[..split]) {
                                commit_guardian(
                                    &mut owned, &target, &before, &text, &permit, deadline,
                                )
                            } else {
                                0
                            }
                        } else {
                            0
                        }
                    } else {
                        0
                    }
                }
                _ => break,
            };
            let (reported_phase, reported_hresult) = failure.unwrap_or((PHASE.load(Ordering::Relaxed), NATIVE_HRESULT.load(Ordering::Relaxed)));
            let mut reply = vec![result, reported_phase];
            reply.extend_from_slice(&reported_hresult.to_le_bytes());
            reply.push(SOURCE_REFUSAL.load(Ordering::Relaxed));
            reply.extend_from_slice(&TAIL_HRESULT.load(Ordering::Relaxed).to_le_bytes());
            reply.extend_from_slice(&RESTORE_HRESULT.load(Ordering::Relaxed).to_le_bytes());
            if frame[0]==9 {
                let (vt,hresult,present)=super::reservation::popup_pattern_diagnostics();
                reply.extend_from_slice(&vt.to_le_bytes());reply.extend_from_slice(&hresult.to_le_bytes());reply.push(present);
            }
            if frame[0]==6 && result==1 {
                if let Some(g)=reservation.as_ref().and_then(|o|o.geometry.as_ref()) { reply.extend(encode_reservation_geometry(g)); }
            }
            if matches!(frame[0],2|5){reply.push(u8::from(focus_moved));}
            if frame[0]==7 && matches!(result,1|2) {
                let o=reservation.as_ref().unwrap();
                reply.extend_from_slice(&(o.source().len() as u32).to_le_bytes());
                reply.extend_from_slice(o.source().as_bytes());
                if result==1 {if let Some(g)=o.geometry.as_ref(){reply.extend(encode_reservation_geometry(g));}}
                else {reservation.take();}
            }
            if write_frame(&mut output, &reply).is_err() || (frame[0] == 5 && result == 1) {
                break;
            }
        }
        // Never kill this helper as a parent's job child. A failed cleanup retains
        // the exact native range and retries while the host is transiently busy.
        loop {
            // Keep exact ranges alive through arbitrarily long transient provider
            // failures. HWND/PID destruction is a distinct terminal boundary;
            // never direct a stale Backspace at a replacement window.
            if owned.as_ref().is_some_and(|o|source_gone(&o.target)){owned.take();source_destroyed=true;}
            if reservation.as_ref().is_some_and(|o|o.host_gone()){reservation.take();source_destroyed=true;}
            if owned.as_ref().is_none_or(|o|o.remove().is_ok())
                && reservation.as_mut().is_none_or(|o|o.remove().is_ok()) {
                owned.take();reservation.take();break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let code=if source_destroyed {4}else{0};
        drop(owned);
        drop(reservation);
        unsafe { CoUninitialize() };
        Some(code)
    }

    fn source_gone(target:&writepilot_field::Target)->bool {
        let hwnd=HWND(target.focus as *mut _);let mut pid=0;
        unsafe{GetWindowThreadProcessId(hwnd,Some(&mut pid));}
        !unsafe{IsWindow(Some(hwnd))}.as_bool() || pid!=target.pid
    }

    fn clear_remote(
        owned: &mut Option<RemoteOwned>,
        bridge: &mut Bridge,
        state: &Shared,
    ) -> NativeResult<()> {
        if owned.as_ref().is_some_and(|o|o.kind==PreviewKind::Reservation) { before_clear(state)?; }
        if let Some(o) = owned.as_ref() {
            *state
                .cancelled_source
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some((o.target.clone(), o.before.clone(), o.kind));
            (o.ack)(false);
        }
        let result=bridge.call(2,None,"","");
        if bridge.focus_moved {state.focus_invalidated.store(true,Ordering::Release);}
        if result != Ok(1) {
            if state.set_cleanup_unconfirmed(true) {
                writepilot_hook::fail_input_barrier();
            }
            return Err(unavailable());
        }
        owned.take();
        closed(state);
        state.deactivate();
        state.source.lock().unwrap_or_else(|e|e.into_inner()).take();
        state.clearing.store(false, Ordering::Release);
        // Keep the transaction type for a hook packet whose blocks() check won
        // just before active became false. kind() still returns None when idle;
        // the next show replaces this value before becoming active.
        *state.reservation_geometry.lock().unwrap_or_else(|e|e.into_inner())=None;
        state.recovery.lock().unwrap_or_else(|e|e.into_inner()).take();
        state.retained_phase.store(0,Ordering::Release);state.retained_busy.store(false,Ordering::Release);
        state.retained_changed.store(true,Ordering::Release);
        writepilot_hook::wake_input_barrier();
        Ok(())
    }

    fn before_clear(state:&Shared)->NativeResult<()> {
        let callback=state.before_clear.lock().unwrap_or_else(|e|e.into_inner()).clone();
        let Some(callback)=callback else{return Ok(());};
        let poll=callback();
        let started=std::time::Instant::now();
        loop {
            match poll() {Some(true)=>return Ok(()),Some(false)=>return Err(unavailable()),None=>{},}
            if started.elapsed()>=Duration::from_millis(250){return Err(unavailable());}
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn worker(rx: mpsc::Receiver<Job>, state: Arc<Shared>) {
        let mut bridge = match Bridge::start() { Ok(bridge) => Some(bridge), Err(error) => {
            SPAWN_ERROR.store(error.raw_os_error().unwrap_or(0), Ordering::Relaxed); None
        }};
        HELPER_READY.store(bridge.is_some(), Ordering::Relaxed);
        state.available.store(bridge.is_some(), Ordering::Release);
        let mut owned: Option<RemoteOwned> = None;
        // A live/retiring temporary document owns capture until exact cleanup.
        // This strong guard is deliberately local to the native worker, never
        // Shared; Hook::drop must not run on the LL hook thread it joins.
        let mut hook_owner:Option<Arc<Hook>>=None;
        let mut stopping=false;
        loop {
            let job=match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(job)=>job,
                Err(mpsc::RecvTimeoutError::Timeout)=>{
                    if state.clearing.load(Ordering::Acquire) && owned.is_some()
                        && let Some(bridge)=bridge.as_mut(){let _=clear_remote(&mut owned,bridge,&state);}
                    if owned.is_none(){hook_owner.take();if stopping{break;}}
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected)=>break,
            };
            match job {
                Job::Show {
                    kind,
                    epoch,
                    target,
                    before,
                    text,
                    staged,
                    ack,
                    hook_owner:queued_hook,
                } => {
                    if stopping {ack(false);continue;}
                    let Some(bridge) = bridge.as_mut() else {
                        ack(false);
                        state.deactivate();
                        continue;
                    };
                    if state.epoch.load(Ordering::Acquire) != epoch {
                        PARENT_PHASE.store(2, Ordering::Relaxed);
                        ack(false);
                        continue;
                    }
                    if owned.as_ref().is_some_and(|o|o.kind==PreviewKind::Reservation) && before_clear(&state).is_err() {
                        ack(false); state.clearing.store(true,Ordering::Release); continue;
                    }
                    // Keep the previous cleanup owner while staging is pending;
                    // cancelling a replacement must not orphan its native tail.
                    // Candidate must have reached the hook before the native mutation
                    // can expose any characters (same handoff as overlay rendering).
                    for _ in 0..200 {
                        if staged() || state.epoch.load(Ordering::Acquire) != epoch {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    if !staged()
                        || state.epoch.load(Ordering::Acquire) != epoch
                        || !queued_hook.owns_draft_capture()
                    {
                        PARENT_PHASE.store(if !staged() { 3 } else { 2 }, Ordering::Relaxed);
                        ack(false);
                        continue;
                    }
                    if let Some(old)=owned.as_ref(){(old.ack)(false);}
                    hook_owner=Some(queued_hook);
                    state.active.store(true, Ordering::Release);
                    state
                        .projections
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(Projection {
                            target: target.clone(),
                            before: before.clone(),
                            suffix: text.clone(),
                            from_ms: writepilot_hook::now_ms(),
                            until_ms: None,
                        });
                    RPC_SHOW_CALLS.fetch_add(1, Ordering::Relaxed);
                    PARENT_PHASE.store(4, Ordering::Relaxed);
                    let result = bridge.call(if kind==PreviewKind::Reservation {6}else{1}, Some(&target), &before, &text);
                    {
                        let mut projections =
                            state.projections.lock().unwrap_or_else(|e| e.into_inner());
                        let last = projections.len().saturating_sub(1);
                        for p in projections[..last]
                            .iter_mut()
                            .filter(|p| p.until_ms.is_none())
                        {
                            p.until_ms = Some(writepilot_hook::now_ms());
                        }
                    }
                    if result==Ok(1) || owned.is_none() {
                        owned = Some(RemoteOwned {kind,target:target.clone(),before:before.clone(),ack:ack.clone()});
                        if result == Ok(1) {
                            // The helper cleared the old range or verified the retained reservation.
                            state.set_cleanup_unconfirmed(false);
                        }
                    }
                    if result == Ok(1) && state.epoch.load(Ordering::Acquire) == epoch {
                        if kind==PreviewKind::Reservation {
                            *state.reservation_geometry.lock().unwrap_or_else(|e|e.into_inner())=
                                bridge.reservation_geometry.clone().map(|g|(target,before,g));
                        }
                        PARENT_PHASE.store(5, Ordering::Relaxed);
                        ack(true);
                    } else {
                        PARENT_PHASE.store(if result.is_err() { 7 } else { 6 }, Ordering::Relaxed);
                        ack(false);
                        let _ = clear_remote(&mut owned, bridge, &state);
                    }
                }
                Job::Retained{changed}=>{
                    if stopping {continue;}
                    let started=std::time::Instant::now();
                    let result=(||->NativeResult<()> {
                        if state.clearing.load(Ordering::Acquire){return Err(unavailable());}
                        let o=owned.as_mut().filter(|o|o.kind==PreviewKind::Reservation).ok_or_else(unavailable)?;
                        let b=bridge.as_mut().ok_or_else(unavailable)?;
                        if !changed {before_clear(&state)?;}
                        let (result,source)=b.refresh(changed)?;
                        o.before=source.clone();
                        if result==2 {
                            state.clearing.store(true,Ordering::Release);
                            return clear_remote(&mut owned,b,&state);
                        }
                        publish_retained_source(o,b,&state,source)?;
                        state.retained_phase.store(1,Ordering::Release);
                        writepilot_hook::wake_input_barrier();Ok(())
                    })();
                    state.retained_latency_ms.fetch_max(started.elapsed().as_millis() as u64,Ordering::Relaxed);
                    if result.is_err(){
                        state.clearing.store(true,Ordering::Release);
                        if let Some(b)=bridge.as_mut(){let _=clear_remote(&mut owned,b,&state);}
                    }
                }
                Job::Recover{sequence,x,y}=>{
                    if state.clearing.load(Ordering::Acquire) && owned.as_ref().is_some_and(|o|o.kind==PreviewKind::Reservation)
                        && let Some(b)=bridge.as_mut() && before_clear(&state).is_ok() && b.recoverable(x,y)==Ok(true) {
                        *state.recovery.lock().unwrap_or_else(|e|e.into_inner())=Some(RecoveryClick{sequence,x,y,until:writepilot_hook::now_ms()+100});
                        writepilot_hook::wake_input_barrier();
                    }
                }
                Job::DismissPopup{window,pid,epoch}=>{
                    POPUP_JOBS.fetch_add(1,Ordering::Relaxed);POPUP_STAGE.store(3,Ordering::Relaxed);
                    if state.epoch.load(Ordering::Acquire)==epoch && state.clearing.load(Ordering::Acquire)
                        && owned.as_ref().is_some_and(|o|o.kind==PreviewKind::Reservation && o.target.pid==pid)
                        && let Some(b)=bridge.as_mut() {
                        // Consume this intent once; even a timeout may already
                        // have closed the popup. Only a fresh physical pair can
                        // authorize another addressed Close.
                        state.focus_invalidated.store(true,Ordering::Release);
                        POPUP_STAGE.store(4,Ordering::Relaxed);
                        if before_clear(&state).is_ok(){
                            POPUP_STAGE.store(5,Ordering::Relaxed);
                            if b.dismiss_popup(window,pid)==Ok(true){let _=clear_remote(&mut owned,b,&state);}
                        }
                    }
                }
                Job::Clear => {
                    if let Some(b) = bridge.as_mut() {
                        let _ = clear_remote(&mut owned, b, &state);
                    }
                }
                Job::Flush(reply) => {
                    let _ = reply.send(
                        bridge
                            .as_mut()
                            .is_some_and(|b| clear_remote(&mut owned, b, &state).is_ok()),
                    );
                }
                Job::Accept {
                    target,
                    before,
                    text,
                    hook,
                    lease,
                    cancel,
                    result,
                } => {
                    if stopping {let _=result.send(AcceptOutcome::refused(unavailable()));continue;}
                    let outcome = if let Some(b) = bridge.as_mut() {
                        accept_remote(
                            &mut owned, b, &state, &target, &before, &text, &hook, lease, &cancel,
                        )
                    } else {
                        AcceptOutcome::refused(unavailable())
                    };
                    let _ = result.send(outcome);
                }
                Job::Stop(reply) => {
                    let ok = bridge
                        .as_mut()
                        .is_none_or(|b| clear_remote(&mut owned, b, &state).is_ok());
                    let _ = reply.send(ok);
                    if ok{break;}
                    stopping=true;
                }
            }
            if owned.is_none(){hook_owner.take();if stopping{break;}}
        }
        if let Some(mut bridge) = bridge {
            // A live parent must keep its pipe open when renderer clearance is
            // unavailable. Otherwise EOF would incorrectly bypass that fence.
            // Parent-process death closes the pipe in the OS and the guardian
            // can then clean directly after its overlay HWNDs have disappeared.
            while owned.is_some()
                && clear_remote(&mut owned,&mut bridge,&state).is_err() {
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = clear_remote(&mut owned, &mut bridge, &state);
            let _ = bridge.call(5, None, "", "");
            drop(bridge.input); // EOF independently requests cleanup on the guardian.
            let _ = bridge.child.wait();
        }
        state.deactivate();
        hook_owner.take();
        state.retirement.finished();
    }

    fn publish_retained_source(o:&RemoteOwned,b:&Bridge,state:&Shared,source:String)->NativeResult<()> {
        let geometry=b.reservation_geometry.clone().ok_or_else(unavailable)?;
        let now=writepilot_hook::now_ms();
        let mut projections=state.projections.lock().unwrap_or_else(|e|e.into_inner());
        for p in projections.iter_mut().filter(|p|p.until_ms.is_none()){p.until_ms=Some(now);}
        projections.push(Projection {target:o.target.clone(),before:source.clone(),
            suffix:"\n\u{a0}".repeat(geometry.additional_lines as usize),from_ms:now,until_ms:None});
        if projections.len()>16 {let count=projections.len()-16;projections.drain(..count);}
        drop(projections);
        *state.reservation_geometry.lock().unwrap_or_else(|e|e.into_inner())=Some((o.target.clone(),source,geometry));
        state.retained_changed.store(true,Ordering::Release);
        Ok(())
    }

    fn accept_reserved_remote(owned:&mut Option<RemoteOwned>,bridge:&mut Bridge,state:&Shared,
        target:&writepilot_field::Target,before:&str,text:&str,hook:&Hook,lease:AcceptLease,cancel:&AcceptCancellation)->AcceptOutcome {
        let prepare=(||->NativeResult<String> {
            let o=owned.as_ref().filter(|o|o.kind==PreviewKind::Reservation && o.target==*target && o.before==before).ok_or_else(unavailable)?;
            before_clear(state)?;
            let (result,source)=bridge.refresh(false)?;
            if result!=1 || source!=before {return Err(unavailable());}
            let geometry=bridge.reservation_geometry.as_ref().ok_or_else(unavailable)?;
            let _=o;
            Ok("\n\u{a0}".repeat(geometry.additional_lines as usize))
        })();
        let tail=match prepare{Ok(tail)=>tail,Err(error)=>{let _=clear_remote(owned,bridge,state);return AcceptOutcome::refused(error);}};
        state.retained_busy.store(true,Ordering::Release);state.retained_phase.store(3,Ordering::Release);
        let mut outcome=crate::windows_impl::accept_reserved_text(text,before,&tail,target,hook,lease,cancel);
        let refresh=(||->NativeResult<()> {
            let (result,source)=bridge.refresh(outcome.mutation!=MutationRisk::None)?;
            if result!=1 {return Err(unavailable());}
            let expected=format!("{}{}",canonical(before),canonical(text));
            super::retention::confirm_accept(&mut outcome,source==expected);
            let o=owned.as_mut().ok_or_else(unavailable)?;o.before=source.clone();
            publish_retained_source(o,bridge,state,source)
        })();
        if let Err(error)=refresh {
            if outcome.mutation!=MutationRisk::None {outcome.mutation=MutationRisk::Possible;}
            outcome.result=Err(error);let _=clear_remote(owned,bridge,state);
        }else{
            state.retained_phase.store(0,Ordering::Release);state.retained_busy.store(false,Ordering::Release);
            state.retained_changed.store(true,Ordering::Release);writepilot_hook::wake_input_barrier();
        }
        outcome
    }

    fn accept_remote(
        owned: &mut Option<RemoteOwned>,
        bridge: &mut Bridge,
        state: &Shared,
        target: &writepilot_field::Target,
        before: &str,
        text: &str,
        hook: &Hook,
        lease: AcceptLease,
        cancel: &AcceptCancellation,
    ) -> AcceptOutcome {
        if owned.as_ref().is_some_and(|o|o.kind==PreviewKind::Reservation){
            return accept_reserved_remote(owned,bridge,state,target,before,text,hook,lease,cancel);
        }
        let mut handed_permit: Option<Arc<Permit>> = None;
        let mut attempt = || -> NativeResult<()> {
            let o = owned.as_ref().ok_or_else(unavailable)?;
            if o.kind != PreviewKind::Native || o.target != *target
                || o.before != before
                || bridge.call(3, Some(target), before, "")? != 1
            {
                return Err(unavailable());
            }
            let hook_target = writepilot_hook::Target {
                foreground: target.foreground,
                focus: target.focus,
                pid: target.pid,
                element_id: target.element_id.clone(),
            };
            hook.preflight_accept(&hook_target, lease, cancel)?;
            let permit = Permit::create()?;
            let revoke = permit.clone();
            cancel.link_native_revocation(move || revoke.revoke());
            handed_permit = Some(permit.clone());
            let deadline = unsafe { GetTickCount64() }
                .saturating_add(lease.deadline_ms.saturating_sub(writepilot_hook::now_ms()));
            hook.claim_native_accept(&hook_target, lease, cancel)?;
            let remote_handle = permit.duplicate(&bridge.child)?;
            if bridge.call_with_permit(
                4,
                Some(target),
                before,
                text,
                Some((remote_handle, deadline)),
            )? != 2
            {
                return Err(unavailable());
            }
            Ok(())
        };
        let result = attempt();
        let definitely_no_input = result.is_err()
            && handed_permit.as_ref().is_some_and(|permit| {
                permit.revoke(); // wins against every future helper CAS
                permit.state().load(Ordering::Acquire) & 2 == 0
            });
        if definitely_no_input {
            hook.native_no_input(lease, cancel);
        }
        let risk = if result.is_ok() {
            MutationRisk::Confirmed
        } else if definitely_no_input || !cancel.mutation_started() {
            MutationRisk::None
        } else {
            MutationRisk::Possible
        };
        if result.is_ok() {
            if let Some(o) = owned.take() {
                (o.ack)(false);
            }
            closed(state);
            state.deactivate();
            state.clearing.store(false, Ordering::Release);
            writepilot_hook::wake_input_barrier();
        } else {
            let _ = clear_remote(owned, bridge, state);
        }
        AcceptOutcome {
            mutation: risk,
            result,
        }
    }

    fn commit_guardian(
        owned: &mut Option<Owned>,
        target: &writepilot_field::Target,
        before: &str,
        text: &str,
        permit: &Permit,
        deadline: u64,
    ) -> u8 {
        let mut removed = false;
        let mut attempt = || -> NativeResult<()> {
            let o = owned.as_ref().ok_or_else(unavailable)?;
            if o.target != *target || o.original != before {
                return Err(unavailable());
            }
            o.verify(true, true)?;
            o.verify(true, true)?;
            // Once claimed, keyboard replay is still behind the native barrier until
            // removal and the committed insertion have both finished.
            o.remove()?;
            removed = true;
            if !native_window(target, true) {
                return Err(InputError::TargetChanged(
                    "native acceptance focus changed after draft cleanup",
                ));
            }
            unsafe {
                let _collection = EditCollection::new(&o.doc)?;
                let point = native(o.doc.Range(o.start, o.start))?;
                let edit = (|| {
                    if document_text(&o.doc)? != o.original || !native_window(target, true) {
                        return Err(unavailable());
                    }
                    caret(&o.doc, o.start)?;
                    if !permit.claim(deadline) {
                        return Err(InputError::KeyboardDelayExpired);
                    }
                    native(point.SetText(&BSTR::from(text.replace('\n', "\r"))))?;
                    native(point.SetRange(o.start, o.start + text.encode_utf16().count() as i32))?;
                    native(point.SetFont(&o.font))?;
                    let end = o.start + text.encode_utf16().count() as i32;
                    native(native(o.doc.GetSelection())?.SetRange(end, end))?;
                    if document_text(&o.doc)? != format!("{}{}", o.original, canonical(text)) {
                        return Err(unavailable());
                    }
                    caret(&o.doc, end)?;
                    native(o.doc.SetSaved(tomFalse))?;
                    Ok(())
                })();
                edit?;
            }
            Ok(())
        };
        let result = attempt();
        if result.is_ok() || removed {
            owned.take();
        }
        if result.is_ok() {
            2
        } else if removed {
            1
        } else {
            0
        }
    }
}

#[cfg(windows)]
pub fn retirement_pending()->bool {retention::retirement_pending()}

#[cfg(windows)]
pub use native::{Controller, Diagnostics, Acknowledge, Staged, BeforeClear, ClearPoll, diagnostics, reset_diagnostics, observe_hook_ready, helper_from_args, supported, reservation_supported};

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canonical_treats_owned_native_line_separators_as_line_breaks() {
        assert_eq!(canonical("one\u{2028}two\u{2029}three\r\nfour"), "one\ntwo\nthree\nfour");
    }
    fn reading(before: &str, after: &str) -> writepilot_field::Reading {
        writepilot_field::Reading {
            seq: 1,
            at_ms: 20,
            field: writepilot_field::Field::text("native.exe", 1, before, after),
            text_bounds: "field",
            geometry: writepilot_field::Geometry {
                caret: None,
                line: None,
                line_before: None,
                line_step: None,
                element: None,
                dpi: None,
                font: None,
            },
            target: writepilot_field::Target {
                foreground: 1,
                focus: 2,
                pid: 3,
                element: 1,
                element_id: vec![1],
            },
            source_lease: None,
            resume_context_complete: false,
            level: writepilot_field::Level::Uia,
            timings: Default::default(),
            accessibility_off: false,
            accessibility_setup_needed: false,
            no_field: false,
        }
    }
    #[test]
    fn reservation_eligibility_uses_the_widget_and_qt_root_in_any_executable() {
        let mut reading = reading("Hello", "");
        let qt_root = |_: &writepilot_field::Target| retention::supported_qt_root("Qt6112QWindowIcon");
        let other_root = |_: &writepilot_field::Target| retention::supported_qt_root("Chrome_WidgetWin_1");
        reading.field.app = "AyuGram.exe".into();
        reading.field.class_name = "Ui::InputField::Inner".into();
        assert!(!reservation_eligible(&reading, other_root));
        assert!(reservation_eligible(&reading, qt_root));

        reading.field.class_name = "QTextEdit".into();
        assert!(!reservation_eligible(&reading, qt_root));

        reading.field.class_name = "Ui::InputField::Inner".into();
        reading.target.element_id.clear();
        assert!(!reservation_eligible(&reading, qt_root));
    }

    #[test]
    fn strips_only_exact_owned_preview_and_withholds_ambiguous_context() {
        let r = reading("Hello 🦙", " next words");
        let p = Projection {
            target: r.target.clone(),
            before: "Hello 🦙".into(),
            suffix: " next words".into(),
            from_ms: 10,
            until_ms: Some(30),
        };
        let mut exact = r.clone();
        assert!(p.project(&mut exact));
        assert_eq!(exact.field.after, "");
        let mut started_before_insertion = r.clone();
        started_before_insertion.at_ms = 1;
        assert!(p.project(&mut started_before_insertion));
        assert_eq!(started_before_insertion.field.after, "");
        for after in [" next", " next words!", "changed next words"] {
            assert!(!p.project(&mut reading("Hello 🦙", after)));
        }
        let mut late_user_text = r;
        late_user_text.at_ms = 31;
        assert!(p.project(&mut late_user_text));
        assert_eq!(late_user_text.field.after, " next words");
        let mut selected = reading("Hello 🦙", " next words");
        selected.field.has_selection = true;
        assert!(!p.project(&mut selected));
    }
}
