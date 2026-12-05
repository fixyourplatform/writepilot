use super::*;
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    ffi::c_void,
    sync::atomic::{AtomicBool, AtomicU8, Ordering},
    sync::mpsc,
    thread,
    time::Duration,
    time::Instant,
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT, WPARAM},
        Graphics::Gdi::{
            ClientToScreen, MONITOR_DEFAULTTONEAREST, MonitorFromPoint, MonitorFromRect,
            MonitorFromWindow,
        },
        Security::{
            GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation,
            TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel,
        },
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            },
            Threading::{
                GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken,
                PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
            },
            Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_DISPATCH, VT_I4},
        },
        UI::{
            Accessibility::{
                AccessibleObjectFromWindow, CUIAutomation8, HWINEVENTHOOK, IAccessible, ROLE_SYSTEM_TEXT, WindowFromAccessibleObject,
                IUIAutomation, IUIAutomation2, IUIAutomationElement, IUIAutomationEventHandler,
                IUIAutomationEventHandler_Impl, IUIAutomationTextEditPattern,
                IUIAutomationTextPattern, IUIAutomationTextPattern2, IUIAutomationValuePattern,
                IUIAutomationTextRange, IUIAutomationTreeWalker,
                SetWinEventHook, TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start,
                TextUnit_Character, TextUnit_Line, TextUnit_Paragraph, TreeScope_Element, TreeScope_Descendants, UIA_AriaRolePropertyId,
                UIA_AriaPropertiesPropertyId, UIA_AutomationIdPropertyId,
                UIA_ClassNamePropertyId, UIA_ControlTypePropertyId,
                UIA_FrameworkIdPropertyId, UIA_LocalizedControlTypePropertyId, UIA_EVENT_ID,
                UIA_FontNameAttributeId, UIA_FontSizeAttributeId, UIA_ForegroundColorAttributeId,
                UIA_IsPasswordPropertyId, UIA_Text_TextChangedEventId,
                UIA_Text_TextSelectionChangedEventId, UIA_TextEditPatternId, UIA_TextPattern2Id,
                UIA_TextControlTypeId, UIA_TextFlowDirectionsAttributeId, UIA_GroupControlTypeId,
                UIA_TextPatternId, UIA_ValuePatternId, UiaRootObjectId, UnhookWinEvent,
                WINEVENTPROC,
            },
            HiDpi::{
                DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI, SetThreadDpiAwarenessContext,
            },
            Input::{Ime::ImmGetDefaultIMEWnd, KeyboardAndMouse::GetKeyboardLayout},
            WindowsAndMessaging::{
                DispatchMessageW, ES_MULTILINE, EVENT_OBJECT_FOCUS, EVENT_OBJECT_LOCATIONCHANGE,
                EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MOVESIZEEND,
                EVENT_SYSTEM_MOVESIZESTART, GA_ROOT, GUITHREADINFO, GWL_STYLE, GetAncestor,
                GetClassNameW, GetClientRect, GetForegroundWindow, GetGUIThreadInfo,
                GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
                MSG, OBJID_CARET, OBJID_CLIENT,
                OBJID_WINDOW, PM_REMOVE, PeekMessageW, SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW,
                TranslateMessage, WINEVENT_OUTOFCONTEXT, WM_GETOBJECT, WM_IME_CONTROL,
            },
        },
    },
    core::{BOOL, Interface},
};

#[windows::core::implement(IUIAutomationEventHandler)]
struct FocusedTextEvents;
impl IUIAutomationEventHandler_Impl for FocusedTextEvents_Impl {
    fn HandleAutomationEvent(
        &self,
        _sender: windows::core::Ref<IUIAutomationElement>,
        _eventid: UIA_EVENT_ID,
    ) -> windows::core::Result<()> {
        READ_WAKES.fetch_or(ReadWake::Text as u8, Ordering::Release);
        Ok(())
    }
}
thread_local! { static UIA_SUBSCRIPTION: RefCell<Option<(isize,u64,IUIAutomation,IUIAutomationEventHandler)>> = const { RefCell::new(None) }; }
fn document_domain(automation: &IUIAutomation, focused: &IUIAutomationElement) -> Option<String> {
    let walker = unsafe { automation.ControlViewWalker().ok() }?;
    let mut current = Some(focused.clone());
    for _ in 0..16 {
        let element = current?;
        let is_document = unsafe {
            element
                .GetCurrentPropertyValue(UIA_ControlTypePropertyId)
                .ok()
        }
        .and_then(variant_i32)
            == Some(UIA_DOCUMENT);
        if is_document {
            let candidates = [
                unsafe { element.CurrentHelpText().ok().map(|s| s.to_string()) },
                unsafe { element.CurrentName().ok().map(|s| s.to_string()) },
            ];
            for candidate in candidates.into_iter().flatten() {
                if let Some(domain) = domain_from_url(&candidate) {
                    return Some(domain);
                }
            }
            // ValuePattern contains field text, even when domain lookup only wants a URL.
            // Each document (focused or ancestor) needs its own explicit privacy decision;
            // neither the focused field's flag nor a UIA default protects another element.
            if explicit_password(automation, &element).0 == Some(false)
                && let Ok(value) = unsafe {
                element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            } && let Ok(candidate) = unsafe { value.CurrentValue() }
                && let Some(domain) = domain_from_url(&candidate.to_string())
            {
                return Some(domain);
            }
        }
        current = unsafe { walker.GetParentElement(&element).ok() };
    }
    None
}
fn domain_from_url(value: &str) -> Option<String> {
    let rest = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?.rsplit('@').next()?;
    let host = if authority.starts_with('[') {
        authority.split(']').next()?.trim_start_matches('[')
    } else {
        authority.split(':').next()?
    };
    (!host.is_empty()).then(|| host.trim_end_matches('.').to_ascii_lowercase())
}
fn variant_i32(value: windows::Win32::System::Variant::VARIANT) -> Option<i32> {
    if unsafe { value.Anonymous.Anonymous.vt } == windows::Win32::System::Variant::VT_I4 {
        Some(unsafe { value.Anonymous.Anonymous.Anonymous.lVal })
    } else {
        None
    }
}
fn clear_text_events() {
    UIA_SUBSCRIPTION.with(|slot| {
        if let Some((_, _, automation, _)) = slot.borrow_mut().take() {
            unsafe {
                let _ = automation.RemoveAllEventHandlers();
            }
        }
    });
}
fn subscribe_text_events(
    automation: &IUIAutomation,
    element: &IUIAutomationElement,
    hwnd: HWND,
    element_id: u64,
) {
    let key = (hwnd.0 as isize, element_id);
    let already = UIA_SUBSCRIPTION.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.as_ref().is_some_and(|(h, e, _, _)| (*h, *e) == key) {
            return true;
        }
        if let Some((_, _, old, _)) = slot.take() {
            unsafe {
                let _ = old.RemoveAllEventHandlers();
            }
        }
        false
    });
    if already {
        return;
    }
    let handler: IUIAutomationEventHandler = FocusedTextEvents.into();
    let text = unsafe {
        automation.AddAutomationEventHandler(
            UIA_Text_TextChangedEventId,
            element,
            TreeScope_Element,
            None::<&windows::Win32::UI::Accessibility::IUIAutomationCacheRequest>,
            &handler,
        )
    }
    .is_ok();
    let selection = unsafe {
        automation.AddAutomationEventHandler(
            UIA_Text_TextSelectionChangedEventId,
            element,
            TreeScope_Element,
            None::<&windows::Win32::UI::Accessibility::IUIAutomationCacheRequest>,
            &handler,
        )
    }
    .is_ok();
    if text || selection {
        UIA_SUBSCRIPTION
            .with(|slot| *slot.borrow_mut() = Some((key.0, key.1, automation.clone(), handler)));
    }
}

pub(super) struct ComApartment {
    console: console_identity::Client,
    previous_dpi: DPI_AWARENESS_CONTEXT,
    _hooks: Option<HookGuard>,
}
impl ComApartment {
    pub(super) fn initialize() -> Option<Self> {
        if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
            return None;
        }
        Some(Self {
            previous_dpi: unsafe {
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
            },
            _hooks: Some(HookGuard::install()),
            console: console_identity::Client::default(),
        })
    }
}
impl Drop for ComApartment {
    fn drop(&mut self) {
        // Before COM/TLS teardown: Helper::Drop joins its pipe reader thread.
        self.console.shutdown();
        clear_text_events();
        drop(self._hooks.take());
        if !self.previous_dpi.0.is_null() {
            unsafe {
                let _ = SetThreadDpiAwarenessContext(self.previous_dpi);
            }
        }
        unsafe { CoUninitialize() }
    }
}
struct HookGuard {
    hooks: [HWINEVENTHOOK; 6],
    _source: Option<super::source_lease::native::EventGuard>,
}
impl HookGuard {
    fn install() -> Self {
        let callback: WINEVENTPROC = Some(on_win_event);
        let events = [EVENT_SYSTEM_FOREGROUND, EVENT_OBJECT_FOCUS,
            EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND,
            EVENT_SYSTEM_MINIMIZESTART, EVENT_OBJECT_LOCATIONCHANGE];
        let hooks = events.map(|event| unsafe {
            SetWinEventHook(event, event, None, callback, 0, 0, WINEVENT_OUTOFCONTEXT)
        });
        seed_window_placement(unsafe { GetForegroundWindow() });
        Self { hooks, _source: super::source_lease::native::EventGuard::install() }
    }
}
impl Drop for HookGuard {
    fn drop(&mut self) {
        for hook in self.hooks {
            if !hook.0.is_null() {
                unsafe {
                    let _ = UnhookWinEvent(hook);
                }
            }
        }
    }
}
static READ_WAKES: AtomicU8 = AtomicU8::new(0);
thread_local! { static FIRST_CHROMIUM_WINDOWS: RefCell<HashSet<(isize,u32)>> = RefCell::new(HashSet::new()); }
static FOCUS_CHANGED: AtomicBool = AtomicBool::new(false);
static FOCUS_INVALIDATED: AtomicBool = AtomicBool::new(false);
static FOCUS_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
unsafe extern "system" fn on_win_event(
    _: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _: u32,
    _: u32,
) {
    if event == EVENT_SYSTEM_FOREGROUND || event == EVENT_OBJECT_FOCUS {
        FOCUS_CHANGED.store(true, Ordering::Release);
        FOCUS_GENERATION.fetch_add(1, Ordering::AcqRel);
        let foreground = unsafe { GetForegroundWindow() };
        let root = if hwnd.0.is_null() { HWND::default() } else { unsafe { GetAncestor(hwnd, GA_ROOT) } };
        if super::is_foreground_focus_event(hwnd.0 as isize, root.0 as isize,
            foreground.0 as isize, event == EVENT_SYSTEM_FOREGROUND) {
            FOCUS_INVALIDATED.store(true, Ordering::Release);
            if event == EVENT_SYSTEM_FOREGROUND {
                seed_window_placement(foreground);
            }
        }
    }
    let movement = match event {
        EVENT_SYSTEM_MOVESIZESTART => Some(MoveInput::Start),
        EVENT_SYSTEM_MOVESIZEEND => Some(MoveInput::End),
        EVENT_SYSTEM_MINIMIZESTART => Some(MoveInput::MinimizeStart),
        EVENT_OBJECT_LOCATIONCHANGE => {
            if !is_window_object(id_object, id_child) { return; }
            let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
            let foreground = unsafe { GetForegroundWindow() };
            if !super::is_top_level_location(hwnd.0 as isize, root.0 as isize, foreground.0 as isize) { return; }
            let current = read_window_placement(hwnd);
            let previous = WINDOW_PLACEMENT.with(|placement| placement.replace(current));
            if same_window_placement(previous, current) {
                // The provider may still have updated field geometry. Read it without hiding the hint.
                READ_WAKES.fetch_or(ReadWake::Location as u8, Ordering::Release);
                return;
            }
            Some(MoveInput::Location)
        }
        _ => None,
    };
    if let Some(input) = movement { record_movement(input); }
}
thread_local! {
    static WINDOW_PLACEMENT: Cell<Option<WindowPlacement>> = const { Cell::new(None) };
}

fn seed_window_placement(hwnd: HWND) {
    WINDOW_PLACEMENT.with(|placement| placement.set(read_window_placement(hwnd)));
}

fn read_window_placement(hwnd: HWND) -> Option<WindowPlacement> {
    if hwnd.0.is_null() {
        return None;
    }
    let mut process = 0;
    let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process)) };
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if thread == 0 || process == 0 || dpi == 0 {
        return None;
    }
    let mut outer = RECT::default();
    let mut client = RECT::default();
    let mut origin = POINT::default();
    unsafe {
        GetWindowRect(hwnd, &mut outer).ok()?;
        GetClientRect(hwnd, &mut client).ok()?;
        if !ClientToScreen(hwnd, &mut origin).as_bool() {
            return None;
        }
    }
    let placement = WindowPlacement {
        window: hwnd.0 as isize,
        owner: (thread, process),
        outer: rect(outer),
        client: Rect {
            left: origin.x.checked_add(client.left)?,
            top: origin.y.checked_add(client.top)?,
            right: origin.x.checked_add(client.right)?,
            bottom: origin.y.checked_add(client.bottom)?,
        },
        dpi,
        visible: unsafe { IsWindowVisible(hwnd).as_bool() },
        minimized: unsafe { IsIconic(hwnd).as_bool() },
    };
    let mut current_process = 0;
    let current_thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut current_process)) };
    (placement.owner == (current_thread, current_process)).then_some(placement)
}

static MOVE_STATE: std::sync::Mutex<MoveState> = std::sync::Mutex::new(MoveState { moving: false, location_deadline_ms: None });
static MOVE_EVENTS: std::sync::Mutex<Vec<bool>> = std::sync::Mutex::new(Vec::new());
static MOVE_EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
fn move_now_ms() -> u64 { MOVE_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64 }
fn record_movement(input: MoveInput) {
    if let Ok(mut state) = MOVE_STATE.lock() {
        if let Ok(mut events) = MOVE_EVENTS.lock() { events.extend(state.input(input, move_now_ms())); }
    }
}
pub(super) fn take_movement_events() -> Vec<bool> {
    if let Ok(mut state) = MOVE_STATE.lock() {
        if let Ok(mut events) = MOVE_EVENTS.lock() {
            events.extend(state.tick(move_now_ms()));
            return std::mem::take(&mut *events);
        }
    }
    Vec::new()
}
pub(super) fn pump_events() {
    let mut message = MSG::default();
    while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    if FOCUS_CHANGED.swap(false, Ordering::AcqRel) {
        READ_WAKES.fetch_or(ReadWake::Focus as u8, Ordering::Release);
    }
}
pub(super) fn has_pending_event(quiet: bool) -> bool {
    let wakes = READ_WAKES.swap(0, Ordering::AcqRel);
    [ReadWake::Focus, ReadWake::Location, ReadWake::Text].into_iter()
        .any(|source| wakes & source as u8 != 0 && should_wake_read(quiet, source))
}
pub(super) fn discard_background_read_wakes() {
    READ_WAKES.fetch_and(ReadWake::Focus as u8, Ordering::AcqRel);
}
pub(super) fn take_focus_changed() -> bool {
    FOCUS_INVALIDATED.swap(false, Ordering::AcqRel)
}

pub(super) fn spot_is_free(rect: Rect, field: &Target) -> bool {
    let (tx, rx) = mpsc::channel();
    let field = field.clone();
    if thread::Builder::new()
        .name("writepilot-spot-check".into())
        .spawn(move || {
            let previous_dpi = unsafe {
                SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
            };
            let apartment = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let result = if apartment.is_ok() {
                let value = spot_is_free_uia(rect, &field);
                unsafe { CoUninitialize() };
                value
            } else {
                false
            };
            if !previous_dpi.0.is_null() {
                unsafe {
                    let _ = SetThreadDpiAwarenessContext(previous_dpi);
                }
            }
            let _ = tx.send(result);
        })
        .is_err()
    {
        return false;
    }
    rx.recv_timeout(Duration::from_millis(250)).unwrap_or(false)
}

fn spot_is_free_uia(rect: Rect, field: &Target) -> bool {
    if rect.right.saturating_sub(rect.left) < 5 || rect.bottom.saturating_sub(rect.top) < 5 {
        return false;
    }
    let Ok(automation) = (unsafe {
        CoCreateInstance::<_, IUIAutomation>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
    }) else {
        return false;
    };
    let Ok(automation2) = automation.cast::<IUIAutomation2>() else {
        return false;
    };
    if unsafe {
        automation2.SetConnectionTimeout(2000).is_err()
            || automation2.SetTransactionTimeout(2000).is_err()
    } {
        return false;
    }
    let mid_x = rect.left + (rect.right - rect.left) / 2;
    let mid_y = rect.top + (rect.bottom - rect.top) / 2;
    let points = [
        (mid_x, mid_y),
        (rect.left + 2, rect.top + 2),
        (rect.right - 3, rect.top + 2),
        (rect.left + 2, rect.bottom - 3),
        (rect.right - 3, rect.bottom - 3),
    ];
    let own_pid = unsafe { GetCurrentProcessId() } as i32;
    for (x, y) in points {
        let Ok(element) = (unsafe { automation.ElementFromPoint(POINT { x, y }) }) else {
            return false;
        };
        let Ok(process_id) = (unsafe { element.CurrentProcessId() }) else {
            return false;
        };
        // WritePilot's own overlay windows sit above the application and do not occupy its spot.
        if process_id == own_pid {
            continue;
        }
        let runtime_id = unsafe { element.GetRuntimeId() }
            .ok()
            .and_then(safe_array_i32);
        let is_target = !field.element_id.is_empty()
            && runtime_id.as_deref() == Some(field.element_id.as_slice());
        let control_type = unsafe { element.CurrentControlType() }
            .ok()
            .map(|kind| kind.0);
        if super::spot_point_is_occupied(control_type, is_target) {
            return false;
        }
    }
    true
}

fn uia_focus_belongs_to_foreground(
    automation: &IUIAutomation,
    element: &IUIAutomationElement,
    focus_pid: u32,
    foreground_pid: u32,
    foreground: HWND,
) -> windows::core::Result<bool> {
    let element_pid = unsafe { element.CurrentProcessId()? } as u32;
    let foreground = foreground.0 as isize;
    if focused_element_belongs_to_foreground(element_pid, focus_pid, foreground_pid, None, foreground) {
        return Ok(true);
    }

    // A provider in another process can still be hosted in the foreground window.
    let walker = unsafe { automation.RawViewWalker()? };
    let mut node = element.clone();
    for depth in 0..=64 {
        let hwnd = unsafe { node.CurrentNativeWindowHandle()? };
        if !hwnd.0.is_null() {
            let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
            return Ok(focused_element_belongs_to_foreground(
                element_pid, focus_pid, foreground_pid, Some(root.0 as isize), foreground,
            ));
        }
        if depth < 64 {
            node = unsafe { walker.GetParentElement(&node)? };
        }
    }
    Ok(false)
}

fn uia_focus_is_in_window(
    automation: &IUIAutomation,
    element: &IUIAutomationElement,
    window: HWND,
) -> Option<bool> {
    // The raw tree binds windowless focus nodes to the exact HWND, including among windows
    // owned by the same process.
    let root = unsafe { automation.ElementFromHandle(window).ok() }?;
    let walker = unsafe { automation.RawViewWalker().ok() }?;
    let mut current = Some(element.clone());
    for _ in 0..64 {
        let Some(node) = current else { break };
        if unsafe { automation.CompareElements(&node, &root).ok() }?.as_bool() {
            return Some(true);
        }
        current = unsafe { walker.GetParentElement(&node).ok() };
    }
    Some(false)
}

fn uia_runtime_id(element: &IUIAutomationElement) -> Option<Vec<i32>> {
    unsafe { element.GetRuntimeId() }.ok().and_then(safe_array_i32)
}

fn uia_focused_text_candidate(element: &IUIAutomationElement) -> bool {
    let control_type = unsafe { element.CurrentControlType() }
        .ok()
        .map(|kind| kind.0);
    focused_text_candidate(
        control_type,
        || unsafe {
            element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
        }.is_ok(),
        || unsafe {
            element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
        }.is_ok(),
    )
}

struct ReadContext {
    seq: u64,
    at_ms: u64,
    foreground: HWND,
    focus: HWND,
    pid: u32,
    thread_id: u32,
    gui: GUITHREADINFO,
    gui_ok: bool,
    focus_generation: u64,
    app: String,
    compatibility_enabled: bool,
    source_start: Option<SourceLease>,
}

impl ReadContext {
    fn focus_is_current(&self) -> bool {
        let foreground = unsafe { GetForegroundWindow() };
        if foreground != self.foreground {
            return false;
        }
        let tid = unsafe { GetWindowThreadProcessId(foreground, None) };
        let mut gui = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let focus = if unsafe { GetGUIThreadInfo(tid, &mut gui) }.is_ok()
            && !gui.hwndFocus.0.is_null()
        {
            gui.hwndFocus
        } else {
            foreground
        };
        focus == self.focus && FOCUS_GENERATION.load(Ordering::Acquire) == self.focus_generation
    }
}

pub(super) fn read(apartment: &mut ComApartment, seq: u64, at_ms: u64, compatibility: &[String], scope: Option<(u32,isize)>) -> Option<Reading> {
    // Every early exit without a reading drops the subscription so it never outlives the field.
    let reading = read_focused(apartment, seq, at_ms, compatibility, scope);
    if reading.is_none() {
        clear_text_events();
    }
    reading
}

fn read_focused(apartment: &mut ComApartment, seq: u64, at_ms: u64, compatibility: &[String], scope: Option<(u32,isize)>) -> Option<Reading> {
    let focus_generation = FOCUS_GENERATION.load(Ordering::Acquire);
    let started = Instant::now();
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.0.is_null() {
        return None;
    }
    let mut foreground_pid = 0;
    let fg_tid = unsafe { GetWindowThreadProcessId(foreground, Some(&mut foreground_pid)) };
    let mut gui = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    let gui_ok = unsafe { GetGUIThreadInfo(fg_tid, &mut gui) }.is_ok();
    let focus = if gui_ok && !gui.hwndFocus.0.is_null() {
        gui.hwndFocus
    } else {
        foreground
    };
    let mut pid = 0;
    let thread_id = unsafe { GetWindowThreadProcessId(focus, Some(&mut pid)) };
    if scope.is_some_and(|expected| expected.0 == 0 || expected.1 == 0 || expected != (pid,foreground.0 as isize)) {
        return None;
    }
    let app = process_name(pid).unwrap_or_default();
    let focus_only = |app, uia_ms, no_field, reason| {
        clear_text_events();
        Reading {
            seq,
            at_ms,
            field: Field { app, ..Field::default() },
            text_bounds: "document",
            geometry: Geometry {
                caret: None,
                line: None,
                line_before: None,
                line_step: None,
                element: None,
                dpi: None,
                font: None,
            },
            target: Target {
                foreground: foreground.0 as isize,
                focus: focus.0 as isize,
                pid,
                element: 0,
                element_id: Vec::new(),
            },
            source_lease: None,
            resume_context_complete: false,
            level: Level::None,
            timings: Timings {
                total_ms: started.elapsed().as_millis() as u64,
                uia_ms,
                fallback_ms: 0,
                unreadable_reason: Some(reason),
                ..Timings::default()
            },
            accessibility_off: false,
            accessibility_setup_needed: false,
            no_field,
        }
    };
    if is_password_manager(&app) {
        return Some(focus_only(app, 0, false, UnreadableReason::PasswordManager));
    }
    let compatibility_enabled = compatibility
        .iter()
        .any(|name| name.eq_ignore_ascii_case(&app));
    let mut element_start = Instant::now();
    let source_start = super::source_lease::native::begin(
        foreground.0 as isize, focus.0 as isize, pid, pump_events,
    );
    let automation = unsafe {
        CoCreateInstance::<_, IUIAutomation>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
    }
    .ok()
    .filter(|automation| automation.cast::<IUIAutomation2>().is_ok_and(|a2| unsafe {
        a2.SetConnectionTimeout(2000).is_ok() && a2.SetTransactionTimeout(2000).is_ok()
    }));
    let mut element = None;
    if let Some(automation) = automation.as_ref()
        && let Ok(el) = unsafe { automation.GetFocusedElement() }
    {
        if let Some((_, hwnd)) = scope {
            if !uia_focus_is_in_window(automation, &el, HWND(hwnd as *mut _))? {
                return None;
            }
        } else if fg_tid == 0 || thread_id == 0
            || !uia_focus_belongs_to_foreground(automation, &el, pid, foreground_pid, foreground)
                .unwrap_or(false)
        {
            return Some(focus_only(
                app,
                element_start.elapsed().as_millis() as u64,
                no_text_field(None),
                UnreadableReason::FocusNotVerified,
            ));
        }
        element = Some(el);
    }
    let context = ReadContext {
        seq, at_ms, foreground, focus, pid, thread_id, gui, gui_ok, focus_generation,
        app, compatibility_enabled, source_start,
    };
    let mut retry_allowed = true;
    let mut uia_ms = 0;
    let mut fallback_ms = 0;
    loop {
        let mut reading = read_attempt(
            apartment, &context, automation.as_ref(), element, element_start,
        )?;
        reading.timings.uia_ms += uia_ms;
        reading.timings.fallback_ms += fallback_ms;
        if let Some(details) = reading.timings.no_text_field_details.as_mut()
            && let Some(automation) = automation.as_ref()
        {
            let probe_start = Instant::now();
            let fresh = unsafe { automation.GetFocusedElement() }.ok();
            let fresh_id = fresh.as_ref().and_then(uia_runtime_id);
            *details = details.compare_current_focus(
                &reading.target.element_id,
                fresh_id.as_deref(),
            );
            let retry = fresh.filter(|el| {
                retry_allowed
                    && uia_focused_text_candidate(el)
                    && uia_focus_is_in_window(automation, el, foreground) == Some(true)
            });
            pump_events();
            if !context.focus_is_current() {
                return None;
            }
            reading.timings.uia_ms += probe_start.elapsed().as_millis() as u64;
            if let Some(fresh) = retry {
                // Even the same RuntimeId can start exposing patterns after activation.
                // Run all text, password and caret checks on the freshly bound element.
                element = Some(fresh);
                element_start = Instant::now();
                uia_ms = reading.timings.uia_ms;
                fallback_ms = reading.timings.fallback_ms;
                retry_allowed = false;
                continue;
            }
        }
        reading.timings.total_ms = started.elapsed().as_millis() as u64;
        return Some(reading);
    }
}

fn read_attempt(
    apartment: &mut ComApartment,
    context: &ReadContext,
    automation: Option<&IUIAutomation>,
    element: Option<IUIAutomationElement>,
    element_start: Instant,
) -> Option<Reading> {
    let ReadContext {
        seq, at_ms, foreground, focus, pid, thread_id, gui, gui_ok, focus_generation,
        ref app, compatibility_enabled, ref source_start,
    } = *context;
    let mut element_details = None;
    let mut field = Field { password: true, ..Field::default() };
    let mut uia_password = None;
    let mut geometry = Geometry {
        caret: None,
        line: None,
        line_before: None,
        line_step: None,
        element: None,
        dpi: None,
        font: None,
    };
    let mut level = Level::None;
    let mut a11y_off = false;
    let mut editor_a11y = false;
    let mut uia_composing = None;
    let mut non_editable = false;
    let mut element_id = Vec::new();
    let mut text_bounds = "document";
    let mut text_read = TextReadState::Unavailable(UnreadableReason::UiaUnavailable);
    let mut writable_value = false;
    let mut resume_context_complete = false;
    let mut console_proof = None;
    let mut console_helper_launch_us = 0;
    let mut console_helper_round_trip_us = 0;

    if automation.is_none() || element.is_none() {
        clear_text_events();
    }
    if let Some(automation) = automation {
        if let Some(el) = element {
            let prop = |id| unsafe { el.GetCurrentPropertyValue(id) };
            // UIA's ordinary getter substitutes false for an unsupported password flag.
            // Require an explicit provider value before allowing any field text read.
            let (mut password, unsupported_password) = explicit_password(automation, &el);
            uia_password = password;
            let class = prop(UIA_ClassNamePropertyId).ok().and_then(variant_string);
            let name = unsafe { el.CurrentName().ok().map(|v| v.to_string()) }.unwrap_or_default();
            field.element_name = bounded_element_metadata(&name);
            field.class_name = class.as_deref().map(bounded_element_metadata).unwrap_or_default();
            field.automation_id = prop(UIA_AutomationIdPropertyId)
                .ok()
                .and_then(variant_string)
                .map(|value| bounded_element_metadata(&value))
                .unwrap_or_default();
            let aria_role = prop(UIA_AriaRolePropertyId)
                .ok()
                .and_then(variant_string)
                .unwrap_or_default();
            let aria_properties = prop(UIA_AriaPropertiesPropertyId)
                .ok()
                .and_then(variant_string)
                .unwrap_or_default();
            let framework_id = prop(UIA_FrameworkIdPropertyId)
                .ok()
                .and_then(variant_string)
                .unwrap_or_default();
            field.framework_id = bounded_element_metadata(&framework_id);
            let localized_control_type = prop(UIA_LocalizedControlTypePropertyId)
                .ok()
                .and_then(variant_string)
                .unwrap_or_default();
            let control_type = prop(UIA_ControlTypePropertyId)
                .ok()
                .and_then(variant_i32);
            let class_edit = class
                .as_deref()
                .is_some_and(|c| c == "Edit" || c.starts_with("RichEdit"));
            let focused_class = class_name(focus);
            let explicit_multiline = (class_edit
                && class
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case(&focused_class)))
                .then(|| unsafe {
                    GetWindowLongPtrW(focus, GWL_STYLE) as u32 & ES_MULTILINE as u32 != 0
                });
            let signals = edit_signals(
                &framework_id,
                control_type,
                &localized_control_type,
                &aria_role,
                &aria_properties,
                explicit_multiline,
            );
            field.search = signals.search;
            field.single_line = signals.single_line;
            let runtime = uia_runtime_id(&el);
            element_id = runtime.clone().unwrap_or_default();
            let element_known = runtime.is_some();
            let element_id = runtime.as_deref().map(hash_runtime_id).unwrap_or(0);
            field.domain = document_domain(automation, &el);
            field.element = element_id;
            geometry.element = unsafe { el.CurrentBoundingRectangle().ok() }.map(rect);
            let value =
                unsafe { el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }
                    .ok();
            let value_read_only = value
                .as_ref()
                .and_then(|p| unsafe { p.CurrentIsReadOnly().ok() })
                .map(|read_only| read_only.as_bool());
            writable_value = value_read_only == Some(false);
            let value_read_only = value_read_only == Some(true);
            let text =
                unsafe { el.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) };
            element_details = Some(NoTextFieldDetails {
                control_type,
                has_text_pattern: text.is_ok(),
                has_value_pattern: value.is_some(),
                matches_current_focus: None,
            });
            let document = control_type == Some(UIA_DOCUMENT);
            let console_shape = ConsoleInput {
                app,
                native_class: &focused_class,
                automation_id: &field.automation_id,
                password,
                text_pattern: text.is_ok(),
                runtime_id: runtime.as_deref(),
            };
            let password_evidence = if password.is_none() && unsupported_password && document && !value_read_only
                && foreground == focus && classic_console_shape(console_shape)
                && native_console_element_matches(automation, &el, focus, runtime.as_deref())
            {
                let (proof, launch_us, round_trip_us) = apartment.console.prove(focus, pid);
                console_helper_launch_us = launch_us;
                console_helper_round_trip_us = round_trip_us;
                // Re-read UIA identity and the explicit password property after the process boundary.
                // Explicit true, malformed values and failed queries never inherit an earlier proof.
                let (fresh_password, fresh_unsupported) = explicit_password(automation, &el);
                let verified = proof.as_ref().is_some_and(|proof| proof.current())
                    && native_console_element_matches(automation, &el, focus, runtime.as_deref())
                    && FOCUS_GENERATION.load(Ordering::Acquire) == focus_generation;
                field.password = protected_field(fresh_password, fresh_unsupported, verified);
                if !field.password && verified {
                    password = Some(false);
                    console_proof = proof;
                }
                fresh_password
            } else {
                field.password = protected_field(password, unsupported_password, false);
                password
            };
            uia_composing = if field.password {
                None
            } else {
                unsafe {
                    el.GetCurrentPatternAs::<IUIAutomationTextEditPattern>(UIA_TextEditPatternId)
                }
                .ok()
                .and_then(|edit| unsafe { edit.GetActiveComposition().ok() })
                .and_then(|range| unsafe { range.GetText(2).ok() }.map(|text| !text.is_empty()))
            };
            let console = ConsoleInput {
                app,
                native_class: &focused_class,
                automation_id: &field.automation_id,
                password,
                text_pattern: text.is_ok(),
                runtime_id: runtime.as_deref(),
            };
            non_editable = non_editable_target(
                value_read_only,
                document,
                writable_value,
                Some(console),
            );
            if text_events_wanted(element_known, field.password, non_editable, text.is_ok(), writable_value) {
                subscribe_text_events(automation, &el, focus, element_id);
            } else {
                clear_text_events();
            }
            let console_screen = document && !non_editable && classic_console_input(console);
            field.read_only = non_editable;
            field.access.replace = element_known
                && !non_editable
                && (class_edit || writable_value || (text.is_ok() && !document));
            if let Ok(pattern) = text {
                // A present TextPattern must complete both context reads. A failed read is not an
                // unsupported pattern, and compatibility text cannot repair its unknown caret/text.
                text_read = TextReadState::Failed(match (field.password, password_evidence) {
                    (true, Some(true)) => UnreadableReason::PasswordProtected,
                    (true, _) => UnreadableReason::PasswordStatusUnknown,
                    (false, _) => UnreadableReason::TextDocumentUnavailable,
                });
                // No range is read on a non-editable element: the text stays failed (unknown).
                let read_text = text_read_wanted(field.password, non_editable, true, writable_value);
                let own_range = if read_text { unsafe { pattern.RangeFromChild(&el) }.ok() } else { None };
                if !field.password
                    && read_text
                    && let Some((doc, bounds)) = choose_context_document(own_range, console_screen,
                        || unsafe { pattern.DocumentRange().ok() })
                {
                    text_bounds = bounds;
                    let selection = unsafe { pattern.GetSelection() };
                    let selection_count = selection.as_ref().ok().and_then(|ranges| unsafe { ranges.Length().ok() });
                    let range = selection.as_ref().ok().and_then(|ranges| unsafe {
                        (selection_count? > 0).then(|| ranges.GetElement(0).ok()).flatten()
                    });
                    let selection_empty = range.as_ref().and_then(range_is_empty);
                    let selection_known = selection_count.is_some_and(|count| count == 0 || (count > 0 && selection_empty.is_some()));
                    let collapsed_selection = selection_count == Some(1) && selection_empty == Some(true);
                    let name_range_text = if name.is_empty() {
                        String::new()
                    } else {
                        let limit = utf16_len(&name).saturating_add(1).min(BEFORE_CONTEXT_UTF16 + 1);
                        unsafe { doc.GetText(limit as i32) }
                            .ok()
                            .map(|text| remove_object_replacement_characters(&text.to_string()))
                            .unwrap_or_default()
                    };
                    // ValuePattern has no length cap. Query it only for an actual name-only UIA
                    // ambiguity, never for ordinary documents; password fields cannot reach here.
                    let name_only_empty = name_only_text_with_value(
                        &name_range_text,
                        &name,
                        collapsed_selection,
                        || value.as_ref().and_then(|pattern| unsafe {
                            pattern.CurrentValue().ok().map(|text| text.is_empty())
                        }),
                    );
                    field.has_selection = selection_empty == Some(false);
                    field.selected = range
                        .as_ref()
                        .and_then(|selected| complete_range_text(selected, MAX_SELECTED_UTF16))
                        .map(|text| remove_object_replacement_characters(&text))
                        .and_then(|text| selection_for_suggestions(&text))
                        .unwrap_or_default();
                    field.access.selection = selection_known;
                    if let Some(r) = &range {
                        // Compare a clone with the original; do not invoke Select or mutate focus.
                        let clone = unsafe { r.Clone() };
                        field.access.restore_selection = clone.as_ref().is_ok_and(|clone| unsafe {
                            clone
                                .CompareEndpoints(
                                    TextPatternRangeEndpoint_Start,
                                    r,
                                    TextPatternRangeEndpoint_Start,
                                )
                                .ok()
                                == Some(0)
                                && clone
                                    .CompareEndpoints(
                                        TextPatternRangeEndpoint_End,
                                        r,
                                        TextPatternRangeEndpoint_End,
                                    )
                                    .ok()
                                    == Some(0)
                        });
                    } else {
                        field.access.restore_selection = false;
                    }
                    let caret = unsafe {
                        el.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id)
                    }
                    .ok()
                    .and_then(|p| {
                        let mut active = BOOL(0);
                        unsafe { p.GetCaretRange(&mut active).ok() }.filter(|_| active.as_bool())
                    });
                    let anchor = choose_context_caret(caret, range, selection_empty, &doc);
                    let anchor_failure = context_anchor_failure(
                        selection_known,
                        anchor.as_ref().is_some_and(|caret| caret.position_known),
                    );
                    text_read = TextReadState::Failed(anchor_failure.unwrap_or(UnreadableReason::TextContextFailed));
                    if let Some(ContextCaret { range: r, position_known }) = anchor {
                        let original_selection = if field.has_selection {
                            selection.as_ref().ok().and_then(|ranges| unsafe {
                                ranges.GetElement(0).ok()
                            })
                        } else {
                            None
                        };
                        let context_caret_range = if field.has_selection {
                            original_selection.as_ref().and_then(|selected| unsafe {
                                let collapsed = selected.Clone().ok()?;
                                collapsed.MoveEndpointByRange(
                                    TextPatternRangeEndpoint_Start, selected, TextPatternRangeEndpoint_End,
                                ).ok()?;
                                Some(collapsed)
                            })
                        } else {
                            Some(r.clone())
                        };
                        if anchor_failure.is_none()
                            && let Some((before, after, complete)) = context_caret_range.as_ref()
                                .and_then(|caret| read_context_at_editor_anchor(
                                    &doc, caret, original_selection.as_ref(), |range| {
                                        selection_count == Some(1)
                                            && (collapsed_selection || (original_selection.is_some()
                                                && !non_editable && password == Some(false)
                                                && integrity_higher(pid) == Some(false)))
                                            && range_enclosed_by_editor(automation, range, &el)
                                    },
                                    |selected, whole| revalidate_full_editor_selection(
                                        automation, &el, &pattern, &doc, selected, whole, text_bounds,
                                        value.as_ref(),
                                    ) && FOCUS_GENERATION.load(Ordering::Acquire) == focus_generation,
                                ))
                        {
                            let browser = browser_placeholder_probe(automation, &el, &pattern, &doc,
                                class.as_deref().unwrap_or_default(), collapsed_selection, &before, &after);
                            let normalized = placeholder::normalize_context(before, after, name_only_empty, browser);
                            (field.before, field.after) = (normalized.before, normalized.after);
                            field.readable = normalized.readable;
                            resume_context_complete = complete && normalized.readable;
                            text_read = if normalized.readable {
                                TextReadState::Complete
                            } else {
                                TextReadState::Failed(UnreadableReason::PlaceholderUnverified)
                            };
                        }
                        // Geometry can still be useful when context reading failed; do not grant text access.
                        let context_caret_range = context_caret_range.as_ref().unwrap_or(&r);
                        level = Level::Uia;
                        let font = Font {
                            name: unsafe { r.GetAttributeValue(UIA_FontNameAttributeId).ok() }
                                .and_then(variant_string),
                            points: unsafe { r.GetAttributeValue(UIA_FontSizeAttributeId).ok() }
                                .and_then(variant_f64),
                            color: unsafe {
                                r.GetAttributeValue(UIA_ForegroundColorAttributeId).ok()
                            }
                            .and_then(variant_u32),
                        };
                        if font.name.is_some() || font.points.is_some() || font.color.is_some() {
                            geometry.font = Some(font);
                        }
                        let boxr = caret_bounds(context_caret_range).and_then(|candidate| {
                            geometry.element.and_then(|element| {
                                normalize_caret_rect(element, candidate, field.has_selection)
                            })
                        });
                        geometry.caret = boxr.filter(|caret| {
                            geometry
                                .element
                                .is_some_and(|element| caret_belongs_to_element(element, *caret))
                        });
                        let line =
                            unsafe { context_caret_range.Clone().ok() }.and_then(|line| unsafe {
                                line.ExpandToEnclosingUnit(TextUnit_Line).ok()?;
                                Some(line)
                            });
                        geometry.line = line
                            .as_ref()
                            .and_then(|line| range_bounds_for_caret(line, geometry.caret));
                        if let Some(line) = line {
                            let before = unsafe { line.Clone().ok() }.and_then(|before| unsafe {
                                before
                                    .MoveEndpointByRange(
                                        TextPatternRangeEndpoint_End,
                                        &r,
                                        TextPatternRangeEndpoint_Start,
                                    )
                                    .ok()?;
                                let text = complete_range_text(&before, MAX_LINE_BEFORE_UTF16)?;
                                let caret_rect = geometry.caret?;
                                let values = before.GetBoundingRectangles().ok().and_then(safe_array_f64)?;
                                let bounds = visual_prefix_bounds(&values, &text, caret_rect)?;
                                (!text.is_empty()).then_some((
                                    bounds,
                                    remove_object_replacement_characters(&text),
                                ))
                            });
                            geometry.line_before = before;
                        }
                        geometry.line_step = line_step(context_caret_range, geometry.line);
                        if geometry.line_before.is_none()
                            && position_known && field.readable && !field.has_selection
                            && let Some(caret_rect) = geometry.caret {
                            let deadline = Instant::now() + Duration::from_millis(250);
                            if let Some(visual) = read_visual_line_before(&doc, context_caret_range, caret_rect,
                                || Instant::now() < deadline) {
                                geometry.line = Some(visual.bounds);
                                geometry.line_before = Some((visual.bounds, visual.text));
                                // TextUnit_Line in Qt skips soft wraps. The adjacent character
                                // row gives the actual line advance instead of paragraph height.
                                geometry.line_step = visual.line_step;
                            }
                        }
                    }
                }
            } else {
                let class_name = class_name(focus);
                let mut title = [0u16; 512];
                let _ = unsafe { GetClassNameW(focus, &mut title) };
                a11y_off =
                    class_name == "Chrome_RenderWidgetHostHWND" || class_name.contains("Chrome");
                text_read = TextReadState::Unavailable(if a11y_off {
                    UnreadableReason::ChromiumAccessibilityOff
                } else if password_evidence == Some(true) {
                    UnreadableReason::PasswordProtected
                } else {
                    UnreadableReason::TextPatternUnavailable
                });
            }
            editor_a11y = name.contains("The editor is not accessible");
            if editor_a11y {
                text_read = TextReadState::Failed(UnreadableReason::EditorAccessibilitySetup);
                field.readable = false;
                field.before.clear();
                field.after.clear();
                field.access.selection = false;
                field.access.restore_selection = false;
                field.access.replace = false;
            }
        } else {
            text_read = TextReadState::Unavailable(UnreadableReason::UiaFocusUnavailable);
            clear_text_events();
        }
    } else {
        clear_text_events();
    }
    let uia_ms = element_start.elapsed().as_millis() as u64;
    let fallback_start = Instant::now();
    if compatibility_enabled && geometry.element.is_none() {
        geometry.element = msaa_element_deadline(focus);
    }
    if geometry.caret.is_none()
        && let Some(candidate) = msaa_caret_deadline(focus)
        && geometry.element.is_some_and(|element| {
            normalize_caret_rect(element, candidate, false)
                .is_some_and(|caret| caret_belongs_to_element(element, caret))
        })
    {
        geometry.caret = Some(candidate);
        if level == Level::None {
            level = Level::Msaa;
        }
    }
    if compatibility_enabled && text_read.allows_compatibility_text()
        && !field.readable && uia_password != Some(true) && !non_editable
    {
        let binding = MsaaTarget { foreground: foreground.0 as isize, focus: focus.0 as isize, pid };
        if let Some(text) = msaa_value_deadline(binding, uia_password) {
            (field.before, field.after) = context_windows(&text, "");
            field.password = false;
            field.readable = true;
            level = Level::Msaa;
        }
    }
    if level == Level::None || geometry.caret.is_none() {
        // Caret-only fallback; never report text as readable from this source.
        if gui_ok && !gui.hwndCaret.0.is_null() {
            let mut p = POINT {
                x: gui.rcCaret.left,
                y: gui.rcCaret.top,
            };
            if unsafe { ClientToScreen(gui.hwndCaret, &mut p) }.as_bool() {
                let candidate = Rect {
                    left: p.x,
                    top: p.y,
                    right: p.x,
                    bottom: p.y + gui.rcCaret.bottom - gui.rcCaret.top,
                };
                if geometry
                    .element
                    .is_some_and(|element| caret_belongs_to_element(element, candidate))
                {
                    geometry.caret = Some(candidate);
                    level = Level::GetGuiThreadInfo;
                }
            }
        }
    }
    let monitor = match dpi_anchor(geometry.caret, geometry.element) {
        Some(DpiAnchor::CaretPoint { x, y }) => unsafe {
            MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST)
        },
        Some(DpiAnchor::Element(element)) => {
            let bounds = RECT {
                left: element.left,
                top: element.top,
                right: element.right,
                bottom: element.bottom,
            };
            unsafe { MonitorFromRect(&bounds, MONITOR_DEFAULTTONEAREST) }
        }
        None => unsafe { MonitorFromWindow(focus, MONITOR_DEFAULTTONEAREST) },
    };
    let mut x = 0;
    let mut y = 0;
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) }.is_ok() {
        geometry.dpi = Some(x);
    }
    let class = class_name(focus);
    if class == "Chrome_RenderWidgetHostHWND"
        && FIRST_CHROMIUM_WINDOWS.with(|set| set.borrow_mut().insert((focus.0 as isize, pid)))
    {
        let mut result = 0usize;
        let _ = unsafe {
            SendMessageTimeoutW(
                focus,
                WM_GETOBJECT,
                WPARAM(OBJID_CLIENT.0 as u32 as usize),
                LPARAM(UiaRootObjectId as isize),
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                200,
                Some(&mut result),
            )
        };
    }
    field.app = app.clone();
    let elevated = integrity_higher(pid).unwrap_or(true);
    field.access.elevated = elevated;
    if elevated {
        field.access.replace = false;
    }
    let target = Target {
        foreground: foreground.0 as isize,
        focus: focus.0 as isize,
        pid,
        element: field.element,
        element_id,
    };
    // IME status is an out-of-process message with a strict 200 ms bound. Unknown status is treated as composition.
    let hkl = unsafe { GetKeyboardLayout(thread_id) }.0 as usize;
    let ime_layout = parse_hkl_ime(hkl);
    let ime = unsafe { ImmGetDefaultIMEWnd(focus) };
    let mut status = 0usize;
    const IMC_GETOPENSTATUS: usize = 0x0005;
    let sent = unsafe {
        SendMessageTimeoutW(
            ime,
            WM_IME_CONTROL,
            WPARAM(IMC_GETOPENSTATUS),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            200,
            Some(&mut status),
        )
    };
    field.composing = uia_composing.unwrap_or(sent.0 == 0 || status != 0 || ime_layout);
    pump_events();
    let source_lease = super::source_lease::native::finish(&target, source_start.clone(), pump_events);
    // Discard a snapshot if focus or foreground changed while an out-of-process provider was answering.
    if !context.focus_is_current() || console_proof.as_ref().is_some_and(|proof| !proof.current()) {
        return None;
    }
    let fallback_ms = fallback_start.elapsed().as_millis() as u64;
    let no_field = no_text_field(Some(FieldEvidence {
        text_read,
        writable_value,
        has_caret: geometry.caret.is_some(),
        level,
        accessibility_blocked: a11y_off || editor_a11y,
        // `field.password` also protects providers whose password status is unknown.
        password: uia_password == Some(true),
    }));
    let unreadable_reason = text_read.unreadable_reason(field.readable, no_field);
    let no_text_field_details = element_details
        .filter(|_| unreadable_reason == Some(UnreadableReason::NoTextField));
    Some(Reading {
        seq,
        at_ms,
        field,
        text_bounds,
        geometry,
        target,
        source_lease,
        resume_context_complete,
        level,
        timings: Timings {
            uia_ms,
            fallback_ms,
            console_helper_launch_us,
            console_helper_round_trip_us,
            unreadable_reason,
            no_text_field_details,
            ..Timings::default()
        },
        accessibility_off: a11y_off,
        accessibility_setup_needed: editor_a11y,
        no_field,
    })
}

fn explicit_password(automation: &IUIAutomation, element: &IUIAutomationElement) -> (Option<bool>, bool) {
    let Ok(value) = (unsafe { element.GetCurrentPropertyValueEx(UIA_IsPasswordPropertyId, true) }) else {
        return (None, false);
    };
    if value.vt() == windows::Win32::System::Variant::VT_BOOL {
        (Some(unsafe { value.Anonymous.Anonymous.Anonymous.boolVal.0 != 0 }), false)
    } else {
        (None, unsafe { automation.CheckNotSupported(&value) }.is_ok_and(|v| v.as_bool()))
    }
}

fn native_console_element_matches(
    automation: &IUIAutomation, focused: &IUIAutomationElement, hwnd: HWND, runtime: Option<&[i32]>,
) -> bool {
    let query = || -> windows::core::Result<bool> {
        unsafe {
            let root = automation.ElementFromHandle(hwnd)?;
            let condition = automation.CreatePropertyCondition(UIA_AutomationIdPropertyId, &VARIANT::from("Text Area"))?;
            let screen = if root.CurrentAutomationId()?.to_string() == "Text Area" {
                root
            } else {
                root.FindFirst(TreeScope_Descendants, &condition)?
            };
            Ok(screen.CurrentControlType()?.0 == 50030
                && automation.CompareElements(focused, &screen)?.as_bool()
                && runtime.is_some_and(|id| !id.is_empty())
                && screen.GetRuntimeId().ok().and_then(safe_array_i32).as_deref() == runtime
                && focused.GetRuntimeId().ok().and_then(safe_array_i32).as_deref() == runtime)
        }
    };
    query().unwrap_or(false)
}

static MSAA_CALL: std::sync::LazyLock<super::bounded_call::BoundedCall> = std::sync::LazyLock::new(super::bounded_call::BoundedCall::default);

fn msaa_caret_deadline(hwnd: HWND) -> Option<Rect> {
    let hwnd_bits = hwnd.0 as isize;
    MSAA_CALL.run("writepilot-msaa-read", Duration::from_millis(250), move || {
            let hwnd = HWND(hwnd_bits as *mut c_void);
            let apartment = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let result = if apartment.is_ok() {
                let value = msaa_caret(hwnd);
                unsafe { CoUninitialize() };
                value
            } else {
                None
            };
            result
        })
        .flatten()
}
fn msaa_value_deadline(target: MsaaTarget, uia_password: Option<bool>) -> Option<String> {
    MSAA_CALL.run("writepilot-msaa-value", Duration::from_millis(250), move || {
            let apartment = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let result = if apartment.is_ok() {
                let value = msaa_value(target, uia_password);
                unsafe { CoUninitialize() };
                value
            } else {
                None
            };
            result
        })
        .flatten()
}
fn msaa_element_deadline(hwnd: HWND) -> Option<Rect> {
    let hwnd_bits = hwnd.0 as isize;
    MSAA_CALL.run("writepilot-msaa-element", Duration::from_millis(250), move || {
            let hwnd = HWND(hwnd_bits as *mut c_void);
            let apartment = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            let result = if apartment.is_ok() {
                let value = msaa_element(hwnd);
                unsafe { CoUninitialize() };
                value
            } else {
                None
            };
            result
        })
        .flatten()
}
fn msaa_element(hwnd: HWND) -> Option<Rect> {
    let mut raw = std::ptr::null_mut();
    unsafe {
        AccessibleObjectFromWindow(hwnd, OBJID_CLIENT.0 as u32, &IAccessible::IID, &mut raw).ok()?
    };
    let accessible: IAccessible = unsafe { Interface::from_raw(raw as *mut _) };
    let child = VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_I4,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { lVal: 0 },
            }),
        },
    };
    let (mut x, mut y, mut width, mut height) = (0, 0, 0, 0);
    unsafe {
        accessible
            .accLocation(&mut x, &mut y, &mut width, &mut height, &child)
            .ok()?
    };
    (width > 0 && height > 0).then_some(Rect {
        left: x,
        top: y,
        right: x.saturating_add(width),
        bottom: y.saturating_add(height),
    })
}
#[derive(Clone, Copy)]
struct MsaaTarget { foreground: isize, focus: isize, pid: u32 }

impl MsaaTarget {
    fn current(self) -> bool {
        let foreground = HWND(self.foreground as *mut c_void);
        let focus = HWND(self.focus as *mut c_void);
        let mut pid = 0;
        let mut gui = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        unsafe {
            let thread = GetWindowThreadProcessId(foreground, None);
            self.pid != 0 && thread != 0 && GetForegroundWindow() == foreground
                && GetWindowThreadProcessId(focus, Some(&mut pid)) != 0 && pid == self.pid
                && GetGUIThreadInfo(thread, &mut gui).is_ok() && gui.hwndFocus == focus
        }
    }
}

fn msaa_text_proof(bound: bool, role: Option<i32>, state: Option<i32>) -> Option<super::msaa_guard::TextProof> {
    use windows::Win32::UI::{Controls::{STATE_SYSTEM_INVISIBLE, STATE_SYSTEM_UNAVAILABLE},
        WindowsAndMessaging::{STATE_SYSTEM_FOCUSED, STATE_SYSTEM_PROTECTED, STATE_SYSTEM_READONLY}};
    let state = state.filter(|state| *state >= 0)? as u32;
    Some(super::msaa_guard::TextProof { bound, text_role: role? == ROLE_SYSTEM_TEXT as i32,
        focused: state & STATE_SYSTEM_FOCUSED != 0, protected: state & STATE_SYSTEM_PROTECTED != 0,
        read_only: state & STATE_SYSTEM_READONLY != 0, invisible: state & STATE_SYSTEM_INVISIBLE.0 != 0,
        unavailable: state & STATE_SYSTEM_UNAVAILABLE.0 != 0 })
}

fn msaa_value(target: MsaaTarget, uia_password: Option<bool>) -> Option<String> {
    if uia_password == Some(true) || !target.current() { return None; }
    let hwnd = HWND(target.focus as *mut c_void);
    let mut raw = std::ptr::null_mut();
    unsafe {
        AccessibleObjectFromWindow(hwnd, OBJID_CLIENT.0 as u32, &IAccessible::IID, &mut raw).ok()?
    };
    if raw.is_null() { return None; }
    let root: IAccessible = unsafe { Interface::from_raw(raw as *mut _) };
    let focused = unsafe { root.accFocus().ok()? };
    let (accessible, child) = unsafe { match focused.Anonymous.Anonymous.vt {
        VT_I4 => (root, focused.Anonymous.Anonymous.Anonymous.lVal),
        VT_DISPATCH => (focused.Anonymous.Anonymous.Anonymous.pdispVal.as_ref()?.cast::<IAccessible>().ok()?, 0),
        _ => return None,
    } };
    if child < 0 { return None; }
    let child = VARIANT::from(child);
    let proof = || {
        let role = unsafe { accessible.get_accRole(&child).ok().and_then(variant_i32) };
        let state = unsafe { accessible.get_accState(&child).ok().and_then(variant_i32) };
        let mut owner = HWND::default();
        let bound = target.current() && unsafe { WindowFromAccessibleObject(&accessible, Some(&mut owner)).is_ok() }
            && owner == hwnd;
        msaa_text_proof(bound, role, state)
    };
    let value = super::msaa_guard::read_value(uia_password, proof(), || {
        unsafe { accessible.get_accValue(&child).ok().map(|value| value.to_string()) }
    })?;
    super::msaa_guard::read_value(uia_password, proof(), || Some(()))?;
    (!value.is_empty()).then_some(value)
}
fn msaa_caret(hwnd: HWND) -> Option<Rect> {
    let mut raw = std::ptr::null_mut();
    unsafe {
        AccessibleObjectFromWindow(hwnd, OBJID_CARET.0 as u32, &IAccessible::IID, &mut raw).ok()?
    };
    let accessible: IAccessible = unsafe { Interface::from_raw(raw as *mut _) };
    let child = VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_I4,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { lVal: 0 },
            }),
        },
    };
    let (mut x, mut y, mut width, mut height) = (0, 0, 0, 0);
    unsafe {
        accessible
            .accLocation(&mut x, &mut y, &mut width, &mut height, &child)
            .ok()?
    };
    (width > 0 || height > 0).then_some(Rect {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    })
}
/// Keep a successful null UIA walker result distinct from a provider failure.
/// The generated convenience wrappers convert that successful null into an error.
fn placeholder_neighbor(
    walker: &IUIAutomationTreeWalker,
    element: &IUIAutomationElement,
    first_child: bool,
) -> windows::core::Result<Option<IUIAutomationElement>> {
    let mut raw = std::ptr::null_mut();
    // SAFETY: these are the generated typed COM methods, not offset-based calls.
    // On success a non-null out pointer transfers exactly one interface reference.
    unsafe {
        let method = if first_child {
            walker.vtable().GetFirstChildElement
        } else {
            walker.vtable().GetNextSiblingElement
        };
        method(walker.as_raw(), element.as_raw(), &mut raw).ok()?;
        Ok((!raw.is_null()).then(|| IUIAutomationElement::from_raw(raw)))
    }
}

fn revalidate_full_editor_selection(
    automation: &IUIAutomation,
    editor: &IUIAutomationElement,
    pattern: &IUIAutomationTextPattern,
    document: &IUIAutomationTextRange,
    selection: &IUIAutomationTextRange,
    whole: &str,
    text_bounds: &str,
    value: Option<&IUIAutomationValuePattern>,
) -> bool {
    let compare = |a: &IUIAutomationTextRange, b: &IUIAutomationTextRange| {
        a.compare_endpoint(TextEndpoint::Start, b, TextEndpoint::Start) == Some(0)
            && a.compare_endpoint(TextEndpoint::End, b, TextEndpoint::End) == Some(0)
    };
    let proof = || -> Option<bool> {
        let focused = unsafe { automation.GetFocusedElement().ok()? };
        if !unsafe { automation.CompareElements(editor, &focused).ok()? }.as_bool()
            || explicit_password(automation, &focused).0 != Some(false)
            || !unsafe { focused.CurrentIsEnabled().ok()? }.as_bool()
            || value.is_some_and(|value| unsafe { value.CurrentIsReadOnly().ok() }.map(|v| v.as_bool()) != Some(false))
        {
            return Some(false);
        }
        let fresh = unsafe { pattern.GetSelection().ok()? };
        if unsafe { fresh.Length().ok()? } != 1 { return Some(false); }
        let selected = unsafe { fresh.GetElement(0).ok()? };
        let doc = unsafe { pattern.DocumentRange().ok()? };
        if !compare(document, &doc) || !compare(selection, &selected)
            || !range_enclosed_by_editor(automation, &selected, &focused)
        {
            return Some(false);
        }
        if text_bounds == "field" {
            let own = unsafe { pattern.RangeFromChild(&focused).ok()? };
            if !compare(&own, &doc) || complete_range_text(&own, BEFORE_CONTEXT_UTF16)? != whole {
                return Some(false);
            }
        }
        Some(complete_range_text(&selected, BEFORE_CONTEXT_UTF16)? == whole
            && complete_range_text(&doc, BEFORE_CONTEXT_UTF16)? == whole)
    };
    proof() == Some(true)
}

fn range_enclosed_by_editor(automation: &IUIAutomation, range: &IUIAutomationTextRange, editor: &IUIAutomationElement) -> bool {
    let Some(walker) = (unsafe { automation.RawViewWalker().ok() }) else { return false; };
    let mut node = unsafe { range.GetEnclosingElement().ok() };
    for _ in 0..64 {
        let Some(current) = node else { return false; };
        let Some(equal) = (unsafe { automation.CompareElements(&current,editor).ok() }) else { return false; };
        if equal.as_bool() { return true; }
        node = unsafe { walker.GetParentElement(&current).ok() };
    }
    false
}

fn placeholder_box(range: &IUIAutomationTextRange) -> Option<placeholder::BoxOnScreen> {
    use windows::Win32::System::{
        Ole::{
            SafeArrayGetDim, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound,
            SafeArrayGetVartype,
        },
        Variant::VT_R8,
    };
    let array = unsafe { range.GetBoundingRectangles().ok()? };
    if array.is_null() {
        return None;
    }
    let _guard = ArrayGuard(array);
    if unsafe { SafeArrayGetDim(array) } != 1
        || unsafe { SafeArrayGetVartype(array).ok()? } != VT_R8
    {
        return None;
    }
    let lo = unsafe { SafeArrayGetLBound(array, 1).ok()? };
    let hi = unsafe { SafeArrayGetUBound(array, 1).ok()? };
    if i64::from(hi) - i64::from(lo) + 1 != 4 {
        return None;
    }
    let mut values = [0.0f64; 4];
    for (offset, value) in values.iter_mut().enumerate() {
        let index = lo.checked_add(offset as i32)?;
        unsafe {
            SafeArrayGetElement(array, &index, value as *mut f64 as *mut c_void).ok()?;
        }
    }
    Some(placeholder::BoxOnScreen {
        left: values[0],
        top: values[1],
        width: values[2],
        height: values[3],
    })
}

/// A CSS pseudo-placeholder is exported as ordinary text by Chromium UIA,
/// including ValuePattern. The native empty-only decoration and out-of-flow
/// layout jointly distinguish it from real text, which advances the trailing BR.
fn browser_placeholder_probe(
    automation: &IUIAutomation,
    element: &IUIAutomationElement,
    pattern: &IUIAutomationTextPattern,
    document: &IUIAutomationTextRange,
    editor_class: &str,
    collapsed_selection: bool,
    before: &str,
    after: &str,
) -> placeholder::Probe {
    if !placeholder::supports_editor(editor_class) { return placeholder::Probe::NoMarker; }
    if placeholder::quill_empty_marker(editor_class) {
        // Quill's native blank state is independent of the host application.
        // Chromium may expose CSS placeholder text, or even text reached through
        // a neighbouring leaf, as the empty editor's TextPattern. It is never
        // writing while the marker is known but contradictory/unverifiable.
        let proven = (|| {
            if !collapsed_selection
                || utf16_len(before).checked_add(utf16_len(after))? > MAX_LINE_BEFORE_UTF16
            { return None; }
            let candidate = format!("{before}{after}");
            if complete_range_text(document, MAX_LINE_BEFORE_UTF16)? != candidate { return None; }
            // This uncapped API is restricted to the observed native empty-only
            // marker, never ordinary documents or ordinary nonempty editors.
            let value = unsafe { element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId).ok()? };
            if !unsafe { value.CurrentValue().ok()? }.is_empty() { return None; }
            if unsafe { element.CurrentClassName().ok()? }.to_string() != editor_class { return None; }
            let selection = unsafe { pattern.GetSelection().ok()? };
            if unsafe { selection.Length().ok()? } != 1 { return None; }
            let caret = unsafe { selection.GetElement(0).ok()? };
            if range_is_empty(&caret) != Some(true) { return None; }
            if complete_range_text(document, MAX_LINE_BEFORE_UTF16)? != candidate { return None; }
            Some(())
        })().is_some();
        return if proven { placeholder::Probe::ProvenEmpty } else { placeholder::Probe::UntrustedKnownMarker };
    }
    // Only this prefix may conclude that no native marker was observed.
    let marker = (|| {
        let candidate = placeholder::candidate_document(before, after)?;
        if complete_range_text(document, MAX_LINE_BEFORE_UTF16 + 1)? != candidate {
            return None;
        }
        let raw_walker = unsafe { automation.RawViewWalker().ok()? };
        let paragraph = placeholder_neighbor(&raw_walker, element, true).ok()??;
        let decoration_class = unsafe { paragraph.CurrentClassName().ok()? }.to_string();
        if !placeholder::has_native_empty_decoration(&decoration_class) {
            return None;
        }
        Some((candidate, raw_walker, paragraph, decoration_class))
    })();
    let Some((candidate, raw_walker, paragraph, decoration_class)) = marker else {
        return placeholder::Probe::NoMarker;
    };
    let evidence = (|| {
        if !collapsed_selection
            || unsafe { paragraph.CurrentControlType().ok()? } != UIA_GroupControlTypeId
            || placeholder_neighbor(&raw_walker, &paragraph, false)
                .ok()?
                .is_some()
        {
            return None;
        }
        // Control view exposes the two text leaves, while raw view also contains
        // the native decorated paragraph and its CSS pseudo-element group.
        let walker = unsafe { automation.ControlViewWalker().ok()? };
        let first = placeholder_neighbor(&walker, element, true).ok()??;
        let second = placeholder_neighbor(&walker, &first, false).ok()??;
        // Three siblings are already too many; never enumerate an arbitrary subtree.
        if placeholder_neighbor(&walker, &second, false)
            .ok()?
            .is_some()
        {
            return None;
        }
        let mut leaves = Vec::with_capacity(2);
        for child in [first, second] {
            if placeholder_neighbor(&walker, &child, true).ok()?.is_some() {
                return None;
            }
            let is_text = unsafe { child.CurrentControlType().ok()? } == UIA_TextControlTypeId;
            if !is_text {
                return None;
            }
            let class_name = unsafe { child.CurrentClassName().ok()? }.to_string();
            let range = unsafe { pattern.RangeFromChild(&child).ok()? };
            let range_text = complete_range_text(&range, MAX_LINE_BEFORE_UTF16 + 1)?;
            let bounds = placeholder_box(&range)?;
            let flow = variant_i32(unsafe {
                range
                    .GetAttributeValue(UIA_TextFlowDirectionsAttributeId)
                    .ok()?
            });
            leaves.push(placeholder::Leaf {
                class_name,
                text: range_text,
                bounds: vec![bounds],
                is_text,
                has_children: false,
                flow,
            });
        }
        let current_paragraph = placeholder_neighbor(&raw_walker, element, true).ok()??;
        if !unsafe {
            automation
                .CompareElements(&paragraph, &current_paragraph)
                .ok()?
        }
        .as_bool()
            || unsafe { current_paragraph.CurrentClassName().ok()? }.to_string() != decoration_class
            || placeholder_neighbor(&raw_walker, &current_paragraph, false)
                .ok()?
                .is_some()
        {
            return None;
        }
        // Native text or its empty-only decoration may change while the bounded
        // tree is read. Never apply proof gathered for an earlier document state.
        if complete_range_text(document, MAX_LINE_BEFORE_UTF16 + 1)? != candidate {
            return None;
        }
        Some(placeholder::Evidence {
            editor_class: editor_class.into(),
            decoration_class: Some(decoration_class),
            document: candidate,
            collapsed_selection,
            leaves: Some(leaves),
        })
    })();
    placeholder::known_marker_probe(before, after, evidence.as_ref())
}
fn rect(r: RECT) -> Rect {
    Rect {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}
fn range_bounds(range: &windows::Win32::UI::Accessibility::IUIAutomationTextRange) -> Option<Rect> {
    let values = unsafe { range.GetBoundingRectangles().ok() }.and_then(safe_array_f64)?;
    (values.len() >= 4).then(|| Rect {
        left: values[0] as i32,
        top: values[1] as i32,
        right: (values[0] + values[2]) as i32,
        bottom: (values[1] + values[3]) as i32,
    })
}
fn range_bounds_for_caret(
    range: &windows::Win32::UI::Accessibility::IUIAutomationTextRange,
    caret: Option<Rect>,
) -> Option<Rect> {
    let values = unsafe { range.GetBoundingRectangles().ok() }.and_then(safe_array_f64)?;
    parse_rectangles(&values, caret)
}
fn line_step(
    range: &windows::Win32::UI::Accessibility::IUIAutomationTextRange,
    current_line: Option<Rect>,
) -> Option<i32> {
    let current = current_line?;
    let next = next_row_in_paragraph(range);
    wrap_line_step(current, next)
}

// A paragraph boundary can carry extra spacing or a differently sized heading.
// Only a following row inside this paragraph measures its downward wrap advance.
fn next_row_in_paragraph(range: &IUIAutomationTextRange) -> Option<Rect> {
    let next = unsafe { range.Clone().ok()? };
    let paragraph = unsafe { range.Clone().ok()? };
    unsafe {
        next.ExpandToEnclosingUnit(TextUnit_Line).ok()?;
        if next.Move(TextUnit_Line, 1).ok()? != 1 { return None; }
        next.ExpandToEnclosingUnit(TextUnit_Line).ok()?;
        paragraph.ExpandToEnclosingUnit(TextUnit_Paragraph).ok()?;
        if next.CompareEndpoints(TextPatternRangeEndpoint_Start, &paragraph, TextPatternRangeEndpoint_End).ok()? >= 0 {
            return None;
        }
    }
    let values = unsafe { next.GetBoundingRectangles().ok() }.and_then(safe_array_f64)?;
    visual_character_bounds(&values)?
}
fn caret_bounds(range: &windows::Win32::UI::Accessibility::IUIAutomationTextRange) -> Option<Rect> {
    if let Some(bounds) = range_bounds(range) {
        return Some(bounds);
    }
    if let Some(bounds) = unsafe { range.Clone().ok() }.and_then(|previous| {
        unsafe {
            previous
                .MoveEndpointByUnit(TextPatternRangeEndpoint_Start, TextUnit_Character, -1)
                .ok()
        }?;
        range_bounds(&previous).map(|bounds| Rect {
            left: bounds.right,
            top: bounds.top,
            right: bounds.right,
            bottom: bounds.bottom,
        })
    }) {
        return Some(bounds);
    }
    unsafe { range.Clone().ok() }.and_then(|next| {
        unsafe {
            next.MoveEndpointByUnit(TextPatternRangeEndpoint_End, TextUnit_Character, 1)
                .ok()
        }?;
        range_bounds(&next).map(|bounds| Rect {
            left: bounds.left,
            top: bounds.top,
            right: bounds.left,
            bottom: bounds.bottom,
        })
    })
}
impl ContextRange for windows::Win32::UI::Accessibility::IUIAutomationTextRange {
    fn clone_range(&self) -> Option<Self> {
        unsafe { self.Clone().ok() }
    }

    fn set_endpoint(&self, endpoint: TextEndpoint, other: &Self, target: TextEndpoint) -> Option<()> {
        let endpoint = match endpoint { TextEndpoint::Start => TextPatternRangeEndpoint_Start, TextEndpoint::End => TextPatternRangeEndpoint_End };
        let target = match target { TextEndpoint::Start => TextPatternRangeEndpoint_Start, TextEndpoint::End => TextPatternRangeEndpoint_End };
        unsafe { self.MoveEndpointByRange(endpoint, other, target).ok() }
    }

    fn text(&self, max_length: i32) -> Option<RangeText> {
        if max_length <= 0 { return None; }
        let text = unsafe { self.GetText(max_length).ok()? };
        decode_range_text(&text, max_length as usize)
    }

    fn move_start(&self, characters: i32) -> Option<i32> {
        unsafe { self.MoveEndpointByUnit(TextPatternRangeEndpoint_Start, TextUnit_Character, characters).ok() }
    }

    fn compare_endpoint(&self, endpoint: TextEndpoint, other: &Self, target: TextEndpoint) -> Option<i32> {
        let endpoint = match endpoint { TextEndpoint::Start => TextPatternRangeEndpoint_Start, TextEndpoint::End => TextPatternRangeEndpoint_End };
        let target = match target { TextEndpoint::Start => TextPatternRangeEndpoint_Start, TextEndpoint::End => TextPatternRangeEndpoint_End };
        unsafe { self.CompareEndpoints(endpoint, other, target).ok() }
    }
}
impl VisualLineRange for windows::Win32::UI::Accessibility::IUIAutomationTextRange {
    fn rectangles(&self) -> Option<Vec<f64>> {
        unsafe { self.GetBoundingRectangles().ok() }.and_then(safe_array_f64)
    }
}
fn variant_string(v: windows::Win32::System::Variant::VARIANT) -> Option<String> {
    if unsafe { v.Anonymous.Anonymous.vt } != windows::Win32::System::Variant::VT_BSTR {
        return None;
    }
    // VARIANT owns this BSTR and frees it through VariantClear on drop. Borrow it while
    // copying the text; extracting another owning BSTR would free the same allocation twice.
    let bstr: &windows::core::BSTR = unsafe { &v.Anonymous.Anonymous.Anonymous.bstrVal };
    Some(bstr.to_string())
}
fn variant_f64(v: windows::Win32::System::Variant::VARIANT) -> Option<f64> {
    if unsafe { v.Anonymous.Anonymous.vt } == windows::Win32::System::Variant::VT_R8 {
        Some(unsafe { v.Anonymous.Anonymous.Anonymous.dblVal })
    } else {
        None
    }
}
fn variant_u32(v: windows::Win32::System::Variant::VARIANT) -> Option<u32> {
    if unsafe { v.Anonymous.Anonymous.vt } == windows::Win32::System::Variant::VT_I4 {
        Some(unsafe { v.Anonymous.Anonymous.Anonymous.lVal as u32 })
    } else {
        None
    }
}
fn safe_array_i32(ptr: *mut windows::Win32::System::Com::SAFEARRAY) -> Option<Vec<i32>> {
    use windows::Win32::System::Ole::{
        SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound,
    };
    if ptr.is_null() {
        return None;
    }
    let _guard = ArrayGuard(ptr);
    let lo = unsafe { SafeArrayGetLBound(ptr, 1).ok()? };
    let hi = unsafe { SafeArrayGetUBound(ptr, 1).ok()? };
    let mut out = Vec::new();
    for i in lo..=hi {
        let mut n = 0i32;
        unsafe { SafeArrayGetElement(ptr, &i, &mut n as *mut _ as *mut c_void).ok()? };
        out.push(n);
    }
    Some(out)
}
fn safe_array_f64(ptr: *mut windows::Win32::System::Com::SAFEARRAY) -> Option<Vec<f64>> {
    use windows::Win32::System::Ole::{
        SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound,
    };
    if ptr.is_null() {
        return None;
    }
    let _guard = ArrayGuard(ptr);
    let lo = unsafe { SafeArrayGetLBound(ptr, 1).ok()? };
    let hi = unsafe { SafeArrayGetUBound(ptr, 1).ok()? };
    let mut out = Vec::new();
    for i in lo..=hi {
        let mut n = 0f64;
        unsafe { SafeArrayGetElement(ptr, &i, &mut n as *mut _ as *mut c_void).ok()? };
        out.push(n);
    }
    Some(out)
}
struct ArrayGuard(*mut windows::Win32::System::Com::SAFEARRAY);
impl Drop for ArrayGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::System::Ole::SafeArrayDestroy(self.0);
        }
    }
}
fn class_name(hwnd: HWND) -> String {
    let mut b = [0u16; 256];
    let n = unsafe { GetClassNameW(hwnd, &mut b) };
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}
fn process_name(pid: u32) -> Option<String> {
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()? };
    let mut b = [0u16; 32768];
    let mut n = b.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(
            h,
            windows::Win32::System::Threading::PROCESS_NAME_FORMAT(0),
            windows::core::PWSTR(b.as_mut_ptr()),
            &mut n,
        )
    }
    .is_ok();
    unsafe {
        let _ = windows::Win32::Foundation::CloseHandle(h);
    };
    if !ok {
        return None;
    }
    std::path::Path::new(&String::from_utf16_lossy(&b[..n as usize]))
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
}
fn integrity_higher(pid: u32) -> Option<bool> {
    fn integrity(process: windows::Win32::Foundation::HANDLE) -> Option<u32> {
        let mut token = windows::Win32::Foundation::HANDLE::default();
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.is_err() {
            return None;
        }
        let mut buffer = [0usize; 128];
        let mut size = 0;
        let result = unsafe {
            GetTokenInformation(
                token,
                TokenIntegrityLevel,
                Some(buffer.as_mut_ptr() as *mut c_void),
                std::mem::size_of_val(&buffer) as u32,
                &mut size,
            )
        };
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(token);
        }
        if result.is_err() {
            return None;
        }
        let label = unsafe { &*(buffer.as_ptr() as *const TOKEN_MANDATORY_LABEL) };
        let sid = label.Label.Sid;
        if sid.0.is_null() {
            return None;
        }
        let count = unsafe { GetSidSubAuthorityCount(sid) };
        if count.is_null() {
            return None;
        }
        let n = unsafe { *count };
        if n == 0 {
            return None;
        }
        let rid = unsafe { GetSidSubAuthority(sid, u32::from(n - 1)) };
        if rid.is_null() {
            return None;
        }
        Some(unsafe { *rid })
    }
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()? };
    let target = integrity(process);
    unsafe {
        let _ = windows::Win32::Foundation::CloseHandle(process);
    }
    Some(target? > integrity(unsafe { GetCurrentProcess() })?)
}

#[cfg(test)]
mod ownership_tests {
    use super::{VARIANT, variant_string};
    use std::{
        process::Command,
        thread,
        time::{Duration, Instant},
    };

    #[test]
    fn sdk_msaa_protected_readonly_and_unfocused_states_never_read_the_value() {
        use windows::Win32::UI::{Accessibility::ROLE_SYSTEM_TEXT,
            Controls::{STATE_SYSTEM_INVISIBLE, STATE_SYSTEM_UNAVAILABLE}, WindowsAndMessaging::{
            STATE_SYSTEM_FOCUSED, STATE_SYSTEM_PROTECTED, STATE_SYSTEM_READONLY,
        }};
        let calls = std::cell::Cell::new(0);
        for state in [STATE_SYSTEM_PROTECTED | STATE_SYSTEM_FOCUSED,
            STATE_SYSTEM_READONLY | STATE_SYSTEM_FOCUSED, STATE_SYSTEM_INVISIBLE.0 | STATE_SYSTEM_FOCUSED,
            STATE_SYSTEM_UNAVAILABLE.0 | STATE_SYSTEM_FOCUSED, 0] {
            let proof = super::msaa_text_proof(true, Some(ROLE_SYSTEM_TEXT as i32), Some(state as i32));
            assert_eq!(crate::msaa_guard::read_value(None, proof, || {
                calls.set(calls.get() + 1); Some("synthetic")
            }), None);
        }
        assert_eq!(calls.get(), 0);
        let valid = super::msaa_text_proof(true, Some(ROLE_SYSTEM_TEXT as i32), Some(STATE_SYSTEM_FOCUSED as i32));
        assert_eq!(crate::msaa_guard::read_value(None, valid, || Some("legacy")), Some("legacy"));
    }

    /// Use the real BSTR allocator and VARIANT destructor. Heap corruption must fail the
    /// child test, without taking down the rest of the test suite or reading any user field.
    #[test]
    fn variant_strings_release_their_bstr_once_in_isolated_process() {
        const CHILD: &str = "WRITEPILOT_VARIANT_STRING_TEST_CHILD";
        const TEST: &str = "windows_impl::ownership_tests::variant_strings_release_their_bstr_once_in_isolated_process";
        if std::env::var_os(CHILD).is_none() {
            let mut child = Command::new(std::env::current_exe().expect("test executable"))
                .args(["--exact", TEST, "--nocapture", "--test-threads=1"])
                .env(CHILD, "1")
                .spawn()
                .expect("start isolated BSTR ownership regression");
            let started = Instant::now();
            loop {
                if let Some(status) = child.try_wait().expect("poll BSTR ownership child") {
                    assert!(
                        status.success(),
                        "BSTR ownership child failed: {status}, code {:#010x}",
                        status.code().unwrap_or(-1) as u32
                    );
                    return;
                }
                if started.elapsed() >= Duration::from_secs(30) {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("BSTR ownership child did not finish within 30 seconds");
                }
                thread::sleep(Duration::from_millis(10));
            }
        }

        assert_eq!(variant_string(VARIANT::default()), None);
        assert_eq!(variant_string(VARIANT::from(42i32)), None);
        assert_eq!(variant_string(VARIANT::from("")), Some(String::new()));
        // Vary allocation sizes and retain independent BSTRs while converting more values.
        // All contents are synthetic; Unicode and embedded NUL exercise BSTR lengths too.
        for round in 0..256 {
            let retained: Vec<_> = (0..16)
                .map(|index| {
                    windows::core::BSTR::from(format!("retained-{round}-{index}-🦙").as_str())
                })
                .collect();
            for repeats in [0, 1, 7, 63, 511, 4096] {
                let expected = format!("metadata-{round}-{}\0tail", "Привет 🦙 ".repeat(repeats));
                let actual = variant_string(VARIANT::from(expected.as_str()));
                assert!(
                    actual.as_deref() == Some(expected.as_str()),
                    "BSTR conversion changed synthetic input at round {round}, repetitions {repeats}"
                );
            }
            for (index, value) in retained.iter().enumerate() {
                assert_eq!(
                    value.to_string(),
                    format!("retained-{round}-{index}-🦙"),
                    "converting another VARIANT changed a live BSTR"
                );
            }
        }
    }
}
