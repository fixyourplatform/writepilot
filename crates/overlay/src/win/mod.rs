//! The overlay thread: the hint window and the list window (DirectComposition, layered window as the fallback) and
//! the icon window, one message loop, commands from any thread that never wait for drawing.

use crate::{Presentation, PresentationKind};

mod backdrop;
mod fit;
mod surface;
mod text;

pub use text::{TextMeasure, font_families};

use crate::{
    Button, IconClick, InputClearance, ListRequest, ListRow, Placement, Rect, Renderer, Request, Status, WrapPlan,
    geometry::{self, ListItemSize, dip_to_px},
    look::{LOOK, Rgba},
    pixel::Plate,
};
use std::{
    cell::RefCell,
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use writepilot_core::screen::{CapturePlan, Rect as ScreenRect};
use surface::{Cell, DComp, Layered, ListPicture, Panel, Picture, Step, is_device_loss};
use text::{Face, Fonts, Laid};
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Direct2D::{D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_TYPE_SOFTWARE},
            Dwm::DwmFlush,
            Dxgi::DXGI_ERROR_DEVICE_REMOVED,
            Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromPoint},
        },
        System::{
            LibraryLoader::GetModuleHandleW,
            Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW},
            Threading::GetCurrentThreadId,
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI, SetThreadDpiAwarenessContext},
            Input::KeyboardAndMouse::{GetAsyncKeyState, ReleaseCapture, SetCapture, VK_MENU},
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW, HWND_TOPMOST, IDC_ARROW,
                GetWindowDisplayAffinity, KillTimer, LWA_ALPHA, LoadCursorW, MA_NOACTIVATE, MSG, PM_NOREMOVE, PeekMessageW,
                PostThreadMessageW, RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
                SWP_NOZORDER, SWP_SHOWWINDOW, WindowFromPoint, GetCursorPos, GetSystemMetrics, GetWindowRect, SM_CXDRAG, SM_CYDRAG,
                WM_MOUSEMOVE,
                SW_SHOWNOACTIVATE, SetLayeredWindowAttributes, SetTimer, SetWindowDisplayAffinity, SetWindowPos, ShowWindow, TranslateMessage,
                WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WINDOW_DISPLAY_AFFINITY,
                WINDOW_EX_STYLE, WM_APP, WM_CAPTURECHANGED, WM_DESTROY, WM_DPICHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE,
                WM_RBUTTONDOWN,
                WM_TIMER, WNDCLASSW, WNDPROC, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
                WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
            },
        },
    },
    core::{PCWSTR, w},
};

const WAKE: u32 = WM_APP + 40;
const CHECK_TIMER: usize = 1;
/// The end of a window's fade-out: the window is hidden then.
const FADE_TIMER: usize = 2;
/// Redraw only while appended text is fading; no field reads or screen fitting on these frames.
const TEXT_FADE_TIMER: usize = 3;
/// A hook request carries only this overlay's exact presentation generation.
const CLEAR_INPUT_PANEL: u32 = WM_APP + 42;
/// The user dropped the dragged strip: it is drawn again at its new place.
const STRIP_DROPPED: u32 = WM_APP + 43;
/// Modifier bits of mouse-button messages (`MK_SHIFT`, `MK_CONTROL`).
const MK_SHIFT: u32 = 0x0004;
const MK_CONTROL: u32 = 0x0008;
/// While something is shown, the Direct3D device is checked this often, so a lost device is noticed and the hint
/// redrawn without waiting for the next command.
const CHECK_MS: u32 = 250;
/// Recreation attempts of the DirectComposition devices before the layered fallback.
const RECREATE_ATTEMPTS: u32 = 3;
/// While on WARP with a hint shown, the hardware device is tried again this often.
const HARDWARE_RETRY: Duration = Duration::from_secs(2);

enum Command {
    ClearForInput(crate::input_clearance::ClearInputCommand),
    PlanWrap(Box<Request>, mpsc::Sender<Result<WrapPlan, String>>),
    Show(Box<Request>),
    TrackedShow(Box<Request>, Presentation),
    TrackedList(Box<ListRequest>, Presentation),
    Hide,
    HideAtOnce,
    ShowList(Box<ListRequest>),
    HideList,
    ShowIcon(Rect, u32),
    /// The icon at a place already chosen ([`crate::geometry::icon_spots`]), at the monitor DPI.
    ShowIconAt(Rect, u32),
    HideIcon,
    SimulateDeviceLoss,
    HideFromCapture(bool),
    Destroy,
}

/// What the last command produced, physical screen pixels. For checks and Diagnostics.
#[derive(Clone, Debug, Default)]
pub struct Frame {
    /// Commands executed so far. Only commands count: the overlay thread's own device checks and redraws do not, so
    /// [`Overlay::wait_frame`] waits for the caller's command.
    pub count: u64,
    /// Identity of the hint whose diagnostics this frame contains.
    pub hint_presentation: Option<(u64, PresentationKind)>,
    /// The last command's error (the device checks of the thread report theirs in [`Status::last_error`]).
    pub error: Option<String>,
    /// Hint window and the panel inside it (mirror); `None` while no hint is shown.
    pub window: Option<Rect>,
    pub panel: Option<Rect>,
    pub baseline_y: i32,
    /// What was drawn: in the line or the mirror panel.
    pub kind: Option<Placement>,
    /// In the line and wrapped over several lines.
    pub wrapped: bool,
    /// Text typed into the field cannot be covered by this hint: drawn in the line, or a panel sharing no pixel with
    /// the field. Only such a hint keeps its pixels while a key reaches the field.
    pub input_safe: bool,
    /// The family guessed for a field that names no font and its relative width error; `None` as the
    /// error when no family matched within 3 % and Segoe UI was taken, or the field's text could not be measured.
    pub guess: Option<(String, Option<f32>)>,
    pub visible: bool,
    /// The field's family is not installed and `Look::substitute_family` was drawn.
    pub font_substituted: bool,
    /// The baseline fitted to the screen's pixels for the shown hint; `None` when not asked for.
    pub fit: Option<crate::pixel::Outcome>,
    /// Ink of the hint in the line and where it came from: `field`, `screen` (the background under the line) or
    /// `theme`; `None` for the panel or no hint.
    pub ink: Option<(crate::Rgba, &'static str)>,
    /// List window, the panel inside it and every item's box; empty while no list is shown.
    pub list_window: Option<Rect>,
    pub list_panel: Option<Rect>,
    pub list_items: Vec<Rect>,
    /// The list is above its anchor (no room below on the monitor).
    pub list_above: bool,
    pub list_visible: bool,
    /// Drawing method of the list window.
    pub list_renderer: Option<Renderer>,
    pub icon: Option<Rect>,
    pub hint_hwnd: usize,
    pub list_hwnd: usize,
    pub icon_hwnd: usize,
    /// When the command finished on the overlay thread.
    pub at: Option<Instant>,
}

impl Frame {
    pub fn ms_since(&self, sent: Instant) -> Option<f64> {
        self.at.map(|at| at.saturating_duration_since(sent).as_secs_f64() * 1000.0)
    }
}

/// Why the overlay could not start: the step and the Windows error.
#[derive(Debug, Clone)]
pub struct StartError {
    pub step: String,
    pub hresult: i32,
    pub message: String,
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: 0x{:08X} {}", self.step, self.hresult as u32, self.message)
    }
}

/// Start measurements.
#[derive(Debug, Clone)]
pub struct StartInfo {
    pub renderer: Renderer,
    /// Devices and windows, milliseconds.
    pub create_ms: f64,
    /// One hidden frame drawn before the overlay is reported ready.
    pub probe_frame_ms: f64,
    /// Direct3D runs on WARP (no hardware device).
    pub warp: bool,
}

struct Shared {
    frame: Mutex<Frame>,
    presentations: Mutex<(u64, [Option<Presentation>; 2])>,
    changed: Condvar,
    status: Mutex<Status>,
    /// Belongs to this renderer generation, never inferred from a closed channel.
    retired_pixels_cleared: std::sync::atomic::AtomicBool,
    dispatcher_rundown_complete: std::sync::atomic::AtomicBool,
    input_panel: crate::panel_input::PanelInput,
    /// Places of the suggestion strip clicked since `Overlay::list_clicks` was last asked, each with the ticket of
    /// the strip it went down on.
    list_clicks: Mutex<Vec<(u64, usize)>>,
    /// Where the user dropped the dragged strip (its panel's top-left corner) since `Overlay::strip_moves`.
    strip_moves: Mutex<Vec<(i32, i32)>>,
}

/// The suggestion display. Dropping it destroys the windows and ends the thread.
pub struct Overlay {
    /// The command channel and the number of commands sent through it, under one lock so the number a command gets
    /// is its place in the channel.
    tx: Arc<Mutex<(mpsc::Sender<(Command, Instant)>, u64)>>,
    thread_id: u32,
    shared: Arc<Shared>,
    events: mpsc::Receiver<IconClick>,
    thread: Option<thread::JoinHandle<()>>,
    pub init: StartInfo,
}

impl Overlay {
    /// Starts the overlay thread. `Renderer::DComp` falls back to the layered window by itself if the devices
    /// cannot be created (the reason goes to [`Status::fallback_reason`]); `Renderer::Layered` forces the fallback.
    pub fn start(preferred: Renderer) -> Result<Overlay, StartError> {
        let (tx, rx) = mpsc::channel();
        let (events_tx, events) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let shared = Arc::new(Shared {
            frame: Mutex::new(Frame::default()),
            presentations: Mutex::new((0, [None, None])),
            changed: Condvar::new(),
            retired_pixels_cleared: std::sync::atomic::AtomicBool::new(false),
            dispatcher_rundown_complete: std::sync::atomic::AtomicBool::new(false),
            input_panel: crate::panel_input::PanelInput::default(),
            list_clicks: Mutex::new(Vec::new()),
            strip_moves: Mutex::new(Vec::new()),
            status: Mutex::new(Status {
                renderer: preferred,
                warp: false,
                fallback_reason: None,
                device_losses: 0,
                device_recreations: 0,
                frames: 0,
                last_frame_ms: None,
                last_frame_at: None,
                last_error: None,
                backdrop_unavailable: None,
                capture_exclusion_unavailable: None,
            }),
        });
        let thread_shared = shared.clone();
        let thread = thread::Builder::new()
            .name("writepilot-overlay".into())
            .spawn(move || run(preferred, rx, ready_tx, thread_shared, events_tx))
            .map_err(|e| StartError { step: "thread".into(), hresult: 0, message: e.to_string() })?;
        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok((thread_id, init))) => Ok(Overlay { tx: Arc::new(Mutex::new((tx, 0))), thread_id, shared, events, thread: Some(thread), init }),
            Ok(Err(error)) => Err(error),
            // The thread sees the dropped receiver when it is ready at last and closes its windows itself.
            Err(e) => Err(StartError { step: "overlay thread start".into(), hresult: 0, message: e.to_string() }),
        }
    }

    fn send(&self, command: Command) -> u64 {
        send(&self.tx, self.thread_id, command)
    }

    /// A handle that shows the icon from another thread: the place of the icon is chosen off the loop's thread,
    /// since asking the application what lies there can take a while.
    pub fn icon_handle(&self) -> IconHandle {
        IconHandle { tx: self.tx.clone(), thread_id: self.thread_id }
    }

    /// Shows or updates the suggestion. Returns the command count before it (for [`Overlay::wait_frame`]).
    pub fn show(&self, request: Request) -> u64 {
        self.send(Command::Show(Box::new(request)))
    }

    /// Plans wrapping on the renderer thread without showing a pane or creating a presentation.
    /// The caller owns request revision/target validation before using this asynchronous result.
    pub fn plan_wrap(&self, request: Request) -> mpsc::Receiver<Result<WrapPlan, String>> {
        let (reply, receiver) = mpsc::channel();
        if !send_checked(&self.tx,self.thread_id,Command::PlanWrap(Box::new(request),reply.clone())).1 {
            let _ = reply.send(Err("wrap planning renderer enqueue or wake failed".into()));
        }
        receiver
    }

    /// Removes old suggestion pixels and acknowledges the composed desktop before host mutation.
    pub fn clear_for_input(&self) -> InputClearance {
        queue_input_clearance(&self.tx,self.thread_id,&self.shared)
    }

    /// A thread-safe producer for native cleanup workers; it owns no icon-event receiver.
    pub fn input_clear_handle(&self) -> InputClearHandle {
        InputClearHandle { tx:self.tx.clone(),thread_id:self.thread_id,shared:self.shared.clone() }
    }

    /// An exact receipt. The caller stages its hook candidate, then calls `receipt.stage()`;
    /// only then may the renderer reveal this command and acknowledge its result.
    pub fn show_tracked(&self, request: Request, kind: PresentationKind) -> Presentation {
        let receipt = self.begin_presentation(kind, request.text.len(), false);
        self.send(Command::TrackedShow(Box::new(request), receipt.clone()));
        receipt
    }

    /// As `show_tracked` for a frame the caller knows only lengthens the text of the previous one at the same place:
    /// the previous receipt is superseded instead of revoked, so the text its lineage has shown stays confirmed while
    /// this one is drawn. Without an unbroken previous hint receipt it is an ordinary `show_tracked`.
    pub fn show_tracked_continuation(&self, request: Request, kind: PresentationKind) -> Presentation {
        let receipt = self.begin_presentation(kind, request.text.len(), true);
        self.send(Command::TrackedShow(Box::new(request), receipt.clone()));
        receipt
    }

    /// The list counterpart of `show_tracked`, with the same staging requirement.
    pub fn show_list_tracked(&self, request: ListRequest) -> Presentation {
        let receipt = self.begin_presentation(PresentationKind::List, 0, false);
        self.send(Command::TrackedList(Box::new(request), receipt.clone()));
        receipt
    }

    fn begin_presentation(&self, kind: PresentationKind, len: usize, continuation: bool) -> Presentation {
        let mut presentations = self.shared.presentations.lock().unwrap_or_else(|e| e.into_inner());
        presentations.0 += 1;
        let thread_id = self.thread_id;
        let mut receipt = Presentation::pending(presentations.0, kind).with_text_len(len).with_staged_wake(move || {
            // Wake the owner thread after runtime has queued the exact candidate to the hook.
            let _ = unsafe { PostThreadMessageW(thread_id, WAKE, WPARAM(0), LPARAM(0)) };
        });
        let index = usize::from(kind == PresentationKind::List);
        if let Some(old) = presentations.1[index].take() {
            if continuation { receipt = receipt.continuing(&old); }
            if receipt.shares_lineage(&old) { old.supersede(); } else { old.revoke(); }
        }
        presentations.1[index] = Some(receipt.clone());
        receipt
    }

    fn revoke_presentation(&self, list: bool) {
        let mut presentations = self.shared.presentations.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = presentations.1[usize::from(list)].take() { old.revoke(); }
    }

    pub fn hide(&self) -> u64 {
        self.revoke_presentation(false);
        self.send(Command::Hide)
    }

    /// Hides the suggestion without the fade-out: the field's window began to move.
    pub fn hide_at_once(&self) -> u64 {
        self.revoke_presentation(false);
        self.send(Command::HideAtOnce)
    }

    /// Shows or updates the list under the caret or the selection; a list without rows hides it.
    pub fn show_list(&self, request: ListRequest) -> u64 {
        self.send(Command::ShowList(Box::new(request)))
    }

    pub fn hide_list(&self) -> u64 {
        self.revoke_presentation(true);
        self.send(Command::HideList)
    }

    /// Shows the icon next to the field (physical pixels, monitor DPI).
    pub fn show_icon(&self, field: Rect, dpi: u32) -> u64 {
        self.send(Command::ShowIcon(field, dpi))
    }

    pub fn hide_icon(&self) -> u64 {
        self.send(Command::HideIcon)
    }

    /// Keeps the hint, list and icon windows out of screenshots and screen recordings (`true`) or lets them in
    /// (`false`, the start state): `SetWindowDisplayAffinity` with `WDA_EXCLUDEFROMCAPTURE` or
    /// `WDA_NONE`. Below Windows 10 2004 the flag would black the windows out instead (Microsoft: it «will behave as
    /// if WDA_MONITOR is applied»), so they stay visible there and [`Status::capture_exclusion_unavailable`] says why.
    pub fn hide_from_capture(&self, hidden: bool) -> u64 {
        self.send(Command::HideFromCapture(hidden))
    }

    /// Makes the next drawing fail as if the graphics device were removed, so the recovery path runs (UI tests
    /// and the Diagnostics self-check). Redraws at once if a hint is shown; a shown list goes through the same at once.
    pub fn simulate_device_loss(&self) -> u64 {
        self.send(Command::SimulateDeviceLoss)
    }

    /// Clicks on the field icon.
    pub fn icon_events(&self) -> &mpsc::Receiver<IconClick> {
        &self.events
    }

    /// Rows of the suggestion strip clicked since the last call, in order, each with the ticket of the strip it
    /// went down on (`ListRequest::ticket`).
    pub fn list_clicks(&self) -> Vec<(u64, usize)> {
        std::mem::take(&mut *self.shared.list_clicks.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Where the user dropped the dragged strip since the last call (its panel's top-left corner, physical screen
    /// pixels), in order; the strip stays there until a request brings another `ListRequest::at`.
    pub fn strip_moves(&self) -> Vec<(i32, i32)> {
        std::mem::take(&mut *self.shared.strip_moves.lock().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn frame(&self) -> Frame {
        self.shared.frame.lock().map(|f| f.clone()).unwrap_or_default()
    }

    pub fn status(&self) -> Status {
        self.shared.status.lock().map(|s| s.clone()).unwrap_or_else(|e| e.into_inner().clone())
    }

    /// Closed lifecycle observation for bounded shutdown checks and diagnostics.
    pub fn dispatcher_rundown_pending() -> bool { backdrop::shutdown_pending() }

    /// Waits until more than `after` commands have run (`after` as returned by the command); the frame, or the error
    /// of the last command.
    pub fn wait_frame(&self, after: u64, timeout: Duration) -> Result<Frame, String> {
        let guard = self.shared.frame.lock().map_err(|_| "frame lock poisoned".to_owned())?;
        let (guard, result) = self
            .shared
            .changed
            .wait_timeout_while(guard, timeout, |f| f.count <= after)
            .map_err(|_| "frame lock poisoned".to_owned())?;
        if result.timed_out() {
            return Err(format!("no frame within {} ms", timeout.as_millis()));
        }
        match &guard.error {
            Some(error) => Err(error.clone()),
            None => Ok(guard.clone()),
        }
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        self.send(Command::Destroy);
        if let Some(handle) = self.thread.take() {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !handle.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}

thread_local! {
    static ICON_EVENTS: RefCell<Option<mpsc::Sender<IconClick>>> = const { RefCell::new(None) };
    /// Where the click windows of the strip's places report.
    static CLICK_SINK: RefCell<Option<Arc<Shared>>> = const { RefCell::new(None) };
    /// The click windows, one per place, in place order.
    static HIT_WINDOWS: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
    /// The left button held down on a place of the strip, chosen on its release.
    static STRIP_PRESS: RefCell<crate::strip_click::StripPress> = RefCell::new(crate::strip_click::StripPress::default());
    /// The strip as drawn last: its panel and window (screen pixels) and the list window that shows it.
    static STRIP_DRAWN: std::cell::Cell<Option<(Rect, Rect, HWND)>> = const { std::cell::Cell::new(None) };
    /// The ticket of the strip drawn last (`ListRequest::ticket`) and of the strip the held press went down on.
    static STRIP_TICKET: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static PRESSED_TICKET: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Where the strip is drawn: the drop at once, then the place the loop brings (`ListRequest::at`).
    static STRIP_PLACE: std::cell::Cell<crate::strip_click::StripPlace> = const { std::cell::Cell::new(crate::strip_click::StripPlace::new()) };
    /// While a drag goes on: the list window and the click windows with where each was at the press.
    static DRAG_WINDOWS: RefCell<Vec<(HWND, RECT)>> = const { RefCell::new(Vec::new()) };
}

/// Click windows: at most this many places in the strip (0–4).
const HIT_WINDOWS_MAX: usize = 5;

type Ready = Result<(u32, StartInfo), StartError>;

fn start_error(step: &str, error: windows::core::Error) -> StartError {
    StartError { step: step.into(), hresult: error.code().0, message: error.message().to_string() }
}

fn ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

fn run(
    preferred: Renderer,
    rx: mpsc::Receiver<(Command, Instant)>,
    ready: mpsc::SyncSender<Ready>,
    shared: Arc<Shared>,
    events: mpsc::Sender<IconClick>,
) {
    // SAFETY: the thread's DPI context is set before its first window: every coordinate is physical and windows do not
    // get scaled by Windows. COM (apartment) for the thread's lifetime, balanced below.
    let com = unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED)
    };
    let retiring = shared.clone();
    serve(preferred, rx, ready, shared, events);
    backdrop::shutdown_queue(|reason| set_status(&retiring, |status| status.last_error = Some(reason.into())));
    retiring.dispatcher_rundown_complete.store(true, std::sync::atomic::Ordering::Release);
    if com.is_ok() {
        // SAFETY: balances the successful CoInitializeEx on this thread.
        unsafe { windows::Win32::System::Com::CoUninitialize() };
    }
}

/// Creates the windows, draws the hidden probe frame, reports ready, pumps messages until `Destroy`.
fn serve(
    preferred: Renderer,
    rx: mpsc::Receiver<(Command, Instant)>,
    ready: mpsc::SyncSender<Ready>,
    shared: Arc<Shared>,
    events: mpsc::Sender<IconClick>,
) {
    let mut message = MSG::default();
    // SAFETY: creates this thread's message queue so PostThreadMessageW works once `ready` is sent.
    let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE) };
    // SAFETY: plain query.
    let thread_id = unsafe { GetCurrentThreadId() };
    ICON_EVENTS.with(|cell| *cell.borrow_mut() = Some(events));
    CLICK_SINK.with(|cell| *cell.borrow_mut() = Some(shared.clone()));
    let started = Instant::now();
    let mut state = match State::create(preferred, shared.clone()) {
        Ok(state) => state,
        Err(error) => {
            let _ = ready.send(Err(error));
            return;
        }
    };
    let mut create_ms = ms(started);
    let mut probe_started = Instant::now();
    if let Err(error) = state.probe_frame() {
        state.destroy();
        let failed = StartError { step: "probe frame".into(), hresult: 0, message: error };
        if state.hint.renderer != Renderer::DComp {
            let _ = ready.send(Err(failed));
            return;
        }
        // A DirectComposition frame that fails for another reason than a lost device (recovery is tried inside
        // `render`) does not stop the overlay: the layered window draws without it.
        let restarted = Instant::now();
        state = match State::create(Renderer::Layered, shared.clone()) {
            Ok(state) => state,
            Err(error) => {
                let _ = ready.send(Err(error));
                return;
            }
        };
        state.set_status(|s| s.fallback_reason = Some(format!("DirectComposition probe frame: {}", failed.message)));
        create_ms += ms(restarted);
        probe_started = Instant::now();
        if let Err(error) = state.probe_frame() {
            state.destroy();
            let _ = ready.send(Err(StartError { step: "probe frame (layered)".into(), hresult: 0, message: error }));
            return;
        }
    }
    let init = StartInfo {
        renderer: state.hint.renderer,
        create_ms,
        probe_frame_ms: ms(probe_started),
        warp: state.hint.warp(),
    };
    if ready.send(Ok((thread_id, init))).is_err() {
        // `start` gave up waiting: nobody will send commands or `Destroy`.
        state.destroy();
        return;
    }
    let mut deferred = std::collections::VecDeque::new();
    'pump: loop {
        // SAFETY: standard message loop of the thread that owns the overlay windows.
        let got = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if got.0 <= 0 {
            break;
        }
        if message.hwnd.is_invalid() && message.message == CLEAR_INPUT_PANEL {
            let outcome = state.clear_panel_for_input(message.wParam.0 as u64);
            state.publish(outcome, Instant::now(), false);
            continue;
        }
        if message.hwnd.is_invalid() && message.message == STRIP_DROPPED {
            state.strip_dropped();
            continue;
        }
        if message.hwnd.is_invalid() && message.message == WAKE {
            deferred.extend(rx.try_iter());
            // A tracked surface cannot become visible before its candidate snapshot is
            // staged. Do not block the overlay thread: hides/icons still run, and stage()
            // posts another WAKE. Superseded commands are dropped by their exact receipt.
            let count = deferred.len();
            for _ in 0..count {
                let (command, sent) = deferred.pop_front().expect("counted command");
                if let Command::TrackedShow(_, receipt) | Command::TrackedList(_, receipt) = &command {
                    if matches!(receipt.status(), crate::PresentationStatus::Failed | crate::PresentationStatus::Revoked) {
                        // Retired commands still count for legacy wait_frame callers.
                        state.publish(Ok(false), sent, true);
                        continue;
                    }
                    if !receipt.staged() { deferred.push_back((command, sent)); continue; }
                }
                let mut completed = None;
                let outcome = match command {
                    Command::ClearForInput(command) => {
                        let result = state.clear_for_input();
                        command.0.complete(result.is_ok());
                        result.map(|()| false)
                    }
                    Command::PlanWrap(request, reply) => {
                        let _ = reply.send(state.plan_wrap(*request));
                        Ok(false)
                    }
                    Command::Show(request) => {
                        state.rendered_hint = None;
                        // An untracked picture replaces whatever a hint lineage had on screen.
                        break_hint_lineage(&state.shared);
                        state.show(*request)
                    },
                    Command::TrackedShow(request, receipt) => {
                        let result = state.show_with_receipt(*request, Some(&receipt));
                        if result.as_ref().is_ok_and(|drawn| *drawn) {
                            state.rendered_hint = Some((receipt.generation, receipt.kind));
                        }
                        // A continuation took this command's place before its paint began: the screen did not
                        // change, so there is nothing to acknowledge and the lineage keeps what it has shown.
                        // A paint that began and failed, or failed visibility, acknowledges failure as before.
                        if !(result.is_err() && receipt.skipped_for_continuation()) {
                            completed = Some((receipt, result.is_ok() && state.hint.visible));
                        }
                        result
                    }
                    Command::TrackedList(request, receipt) => {
                        let result = state.show_list(*request);
                        completed = Some((receipt, result.is_ok() && state.list.visible));
                        result
                    }
                    Command::Hide => state.hide_hint(true),
                    Command::HideAtOnce => state.hide_hint(false),
                    Command::ShowList(request) => state.show_list(*request),
                    Command::HideList => state.hide_list(),
                    Command::ShowIcon(field, dpi) => state.show_icon(field, dpi),
                    Command::ShowIconAt(spot, dpi) => state.draw_icon(spot, dpi),
                    Command::HideIcon => state.hide_icon(),
                    Command::SimulateDeviceLoss => state.simulate(),
                    Command::HideFromCapture(hidden) => state.hide_from_capture(hidden),
                    Command::Destroy => {
                        break 'pump;
                    }
                };
                state.publish(outcome, sent, true);
                if let Some((receipt, visible)) = completed { receipt.complete(visible); }
            }
            continue;
        }
        if message.message == WM_TIMER && message.wParam.0 == CHECK_TIMER {
            state.check_device(message.hwnd);
            continue;
        }
        if message.message == WM_TIMER && message.wParam.0 == FADE_TIMER {
            state.fade_done(message.hwnd);
            continue;
        }
        if message.message == WM_TIMER && message.wParam.0 == TEXT_FADE_TIMER {
            state.animate_text();
            continue;
        }
        // SAFETY: dispatch of a message retrieved by GetMessageW on this thread.
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    // Also retire windows after WM_QUIT/GetMessage failure, not only an explicit command.
    state.destroy();
    let presentations = shared.presentations.lock().unwrap_or_else(|e| e.into_inner());
    for receipt in presentations.1.iter().flatten() { receipt.revoke(); }
}

enum Surface {
    DComp(DComp),
    Layered(Layered),
}

/// What a drawn hint frame looks like, for `Frame`.
struct Drawn {
    window: Rect,
    panel: Option<Rect>,
    baseline_y: i32,
    kind: Placement,
    /// In the line, wrapped over several lines.
    wrapped: bool,
    /// See [`Frame::input_safe`].
    input_safe: bool,
    substituted: bool,
    /// The family guessed for a field without a font and its width error.
    guess: Option<(String, Option<f32>)>,
    /// Ink of the hint in the line and its source.
    ink: Option<(Rgba, &'static str)>,
    /// Where the hint is painted on the screen: the window in the line or the panel, each line of a wrapped hint
    /// (from its own start, not the window's left edge); masked in the next fit while it is still on the screen.
    painted: Vec<Rect>,
}

/// What a drawn list frame looks like, for `Frame`.
struct ListDrawn {
    window: Rect,
    panel: Rect,
    items: Vec<Rect>,
    above: bool,
}

fn set_status(shared: &Shared, f: impl FnOnce(&mut Status)) {
    if let Ok(mut status) = shared.status.lock() {
        f(&mut status);
    }
}

/// A click-through window that is never activated, with its surface: DirectComposition, or the layered window as
/// the fallback, and the recovery after a graphics device loss. The hint window and the list window are one each.
struct Pane {
    class: PCWSTR,
    /// The hint window: its drawing method and fallback reason are the ones `Status` reports.
    main: bool,
    renderer: Renderer,
    hwnd: HWND,
    surface: Option<Surface>,
    visible: bool,
    window: Option<Rect>,
    /// Stable application-sized DComp host. The small image moves inside it in the same Commit as its pixels.
    host: Option<Rect>,
    /// The next drawing fails as after a device loss (`Overlay::simulate_device_loss`).
    simulate: bool,
    hardware_tried: Instant,
    /// The blur under the mirror panel, made at the first panel; DirectComposition only.
    backdrop: Option<backdrop::Backdrop>,
    /// Why there is no blur, once making it failed (not tried again for this window).
    backdrop_error: Option<String>,
    /// The display affinity the window must have: set again on a window made anew.
    affinity: WINDOW_DISPLAY_AFFINITY,
    /// The last fade of the picture's opacity and when it began.
    fade: geometry::Fade,
    fade_at: Instant,
    /// The window is on screen: shown, or fading out after a hide (`visible` is false then).
    on_screen: bool,
}

impl Pane {
    /// `preferred` first; DirectComposition falls back to the layered window if its devices cannot be created.
    fn create(class: PCWSTR, preferred: Renderer, main: bool, shared: &Shared) -> Result<Pane, StartError> {
        let (renderer, hwnd, surface) = match pane_window(class, preferred) {
            Ok((hwnd, surface)) => (preferred, hwnd, surface),
            Err((step, error)) if preferred == Renderer::DComp => {
                let reason = format!("{step}: 0x{:08X} {}", error.code().0 as u32, error.message());
                let (hwnd, surface) = pane_window(class, Renderer::Layered).map_err(|(s, e)| start_error(s, e))?;
                if main {
                    set_status(shared, |s| s.fallback_reason = Some(reason));
                }
                (Renderer::Layered, hwnd, surface)
            }
            Err((step, error)) => return Err(start_error(step, error)),
        };
        if main {
            set_status(shared, |s| s.renderer = renderer);
        }
        Ok(Pane {
            class,
            main,
            renderer,
            hwnd,
            surface,
            visible: false,
            window: None,
            host: None,
            simulate: false,
            hardware_tried: Instant::now(),
            backdrop: None,
            backdrop_error: None,
            affinity: WDA_NONE,
            fade: geometry::Fade { from: 0.0, to: 0.0, secs: 0.0 },
            fade_at: Instant::now(),
            on_screen: false,
        })
    }

    /// One drawing attempt of a frame of `window` (screen pixels) painted by `paint`.
    fn draw(&mut self, w: Rect, anchor: Rect, paint: surface::Painter) -> Step<()> {
        self.draw_over(w, anchor, paint, &[], &|| {})
    }

    /// As [`Pane::draw`], with the blur of what lies under the window at `under` (window pixels) where it can be
    /// made; the blur goes before the picture so a panel that grows never shows its new part without it.
    /// `vanish` runs before a visible host is hidden for a move: the pixels it showed leave the screen.
    fn draw_over(&mut self, w: Rect, anchor: Rect, paint: surface::Painter, under: &[backdrop::Shape], vanish: &dyn Fn()) -> Step<()> {
        let host = if self.renderer == Renderer::DComp {
            // Layered+transparent overlay panes pass this point through to the application's window.
            // Its visible DWM frame also gives Window-mode capture the application's actual bounds.
            let (x, y) = center(anchor);
            let target = unsafe { WindowFromPoint(POINT { x, y }) };
            let frame = writepilot_screen::root_frame(target)
                .map(|r| Rect { x: r.x, y: r.y, w: r.w, h: r.h });
            geometry::composition_host(frame, w)
        } else { w };
        let rehost = self.renderer == Renderer::DComp && self.host != Some(host);
        if rehost {
            // Application/monitor changes can move the host. Hide it until the replacement frame is
            // committed; moving a visible host first would flash its old text in the new rectangle.
            if self.on_screen {
                vanish();
                let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
            }
        }
        let under: Vec<_> = under.iter().map(|&(x, y, width, height, corner)|
            (x + (w.x - host.x) as f32, y + (w.y - host.y) as f32, width, height, corner)).collect();
        self.place_backdrop(&under);
        let simulate = std::mem::take(&mut self.simulate);
        match &mut self.surface {
            Some(Surface::DComp(dcomp)) => {
                if simulate {
                    return Err(("Present (simulated loss)", windows::core::Error::from(DXGI_ERROR_DEVICE_REMOVED)));
                }
                dcomp.frame(w, host, paint)?;
                if rehost {
                    // SAFETY: this thread owns the hidden, nonactivating window; its new frame is ready.
                    surface::at("SetWindowPos host", unsafe {
                        SetWindowPos(self.hwnd, None, host.x, host.y, host.w, host.h,
                            SWP_NOACTIVATE | SWP_NOOWNERZORDER)
                    })?;
                }
                self.host = Some(host);
                self.window = Some(w);
            }
            Some(Surface::Layered(layered)) => {
                if simulate {
                    return Err(("EndDraw (simulated loss)", windows::core::Error::from(surface::D2DERR_RECREATE_TARGET)));
                }
                layered.frame(self.hwnd, w, paint)?;
                self.window = Some(w);
                self.host = Some(w);
            }
            None => return Err(("surface", windows::core::Error::from(DXGI_ERROR_DEVICE_REMOVED))),
        }
        if rehost && self.on_screen {
            // SAFETY: the replacement frame is committed before the host is made visible again.
            let _ = unsafe { ShowWindow(self.hwnd, SW_SHOWNOACTIVATE) };
        }
        Ok(())
    }

    /// Shows, moves or hides the blur. A failure leaves the panel with its translucent tint alone and is reported
    /// in `Status::backdrop_unavailable`; drawing goes on.
    fn place_backdrop(&mut self, under: &[backdrop::Shape]) {
        if !under.is_empty() && self.backdrop.is_none() && self.backdrop_error.is_none() {
            let Some(Surface::DComp(dcomp)) = &self.surface else {
                self.backdrop_error = Some("layered fallback: no composition target for the blur".into());
                return;
            };
            if let Some(reason) = &dcomp.backdrop_unavailable {
                self.backdrop_error = Some(reason.clone());
                return;
            }
            match backdrop::Backdrop::create(&dcomp.compositor, &dcomp.root, LOOK.mirror_backdrop_weight) {
                Ok(b) => self.backdrop = Some(b),
                Err(e) => self.backdrop_error = Some(format!("0x{:08X} {}", e.code().0 as u32, e.message())),
            }
        }
        if let Some(b) = &mut self.backdrop
            && let Err(e) = b.place(under)
        {
            self.backdrop = None;
            self.backdrop_error = Some(format!("place: 0x{:08X} {}", e.code().0 as u32, e.message()));
        }
    }

    fn lost(&self) -> bool {
        match &self.surface {
            Some(Surface::DComp(d)) => d.removed_reason().is_err(),
            Some(Surface::Layered(_)) => false,
            None => true,
        }
    }

    fn warp(&self) -> bool {
        matches!(&self.surface, Some(Surface::DComp(d)) if d.warp)
    }

    /// After a device loss: new devices (the layered window's render target, or the DirectComposition devices, tried
    /// `RECREATE_ATTEMPTS` times), else a new window with the layered fallback.
    fn recover(&mut self, cause: &str, shared: &Shared) -> Result<(), String> {
        set_status(shared, |s| s.device_losses += 1);
        // New devices or a new window start without the old pixels.
        if self.main { break_hint_lineage(shared); }
        // The blur belongs to the old composition tree; it is made again at the next panel.
        self.backdrop = None;
        self.backdrop_error = None;
        let old = self.surface.take();
        if let Some(Surface::Layered(mut layered)) = old {
            let result = layered.recreate();
            self.surface = Some(Surface::Layered(layered));
            result.map_err(|(s, e)| format!("{s}: {}", e.message()))?;
            set_status(shared, |s| s.device_recreations += 1);
            return Ok(());
        }
        // The old devices and the composition target go first: a window takes only one target.
        drop(old);
        let mut last = String::new();
        for attempt in 0..RECREATE_ATTEMPTS {
            if attempt > 0 {
                thread::sleep(Duration::from_millis(200));
            }
            match DComp::create(self.hwnd, true) {
                Ok(dcomp) => {
                    self.surface = Some(Surface::DComp(dcomp));
                    self.settle_opacity()?;
                    set_status(shared, |s| s.device_recreations += 1);
                    return Ok(());
                }
                Err((step, error)) => last = format!("{step}: 0x{:08X}", error.code().0 as u32),
            }
        }
        // The layered fallback needs a window with a redirection bitmap: a new window.
        // SAFETY: our window on this thread.
        let _ = unsafe { DestroyWindow(self.hwnd) };
        self.visible = false;
        self.on_screen = false;
        self.window = None;
        self.host = None;
        self.backdrop_error = None;
        let (hwnd, surface) =
            pane_window(self.class, Renderer::Layered).map_err(|(s, e)| format!("layered fallback {s}: {}", e.message()))?;
        self.hwnd = hwnd;
        self.surface = surface;
        self.renderer = Renderer::Layered;
        if let Err(e) = set_affinity(self.hwnd, self.affinity) {
            set_status(shared, |s| s.capture_exclusion_unavailable = Some(e));
        }
        if self.main {
            let reason = format!("device lost ({cause}), recreation failed {RECREATE_ATTEMPTS} times ({last})");
            set_status(shared, |s| {
                s.renderer = Renderer::Layered;
                s.fallback_reason = Some(reason);
            });
        }
        Ok(())
    }

    /// The picture's opacity now, on the curve of the last fade.
    fn opacity(&self) -> f32 {
        self.fade.at(self.fade_at.elapsed().as_secs_f32())
    }

    /// Starts a fade of the picture (and of the blur under a panel) from where it is now to `to`. The
    /// layered fallback has no compositor: there the change is at once.
    fn fade_to(&mut self, to: f32, full: f32) -> Result<(), String> {
        let fade = geometry::Fade::towards(self.opacity(), to, full);
        let fade = if matches!(self.surface, Some(Surface::DComp(_))) { fade } else { geometry::Fade { secs: 0.0, ..fade } };
        if let Some(Surface::DComp(d)) = &self.surface {
            d.fade(fade).map_err(|(step, error)| format!("visibility {step}: {}", error.message()))?;
        }
        self.fade = fade;
        self.fade_at = Instant::now();
        Ok(())
    }

    /// New devices of a window: the picture takes the opacity the window has (shown or not), with no fade.
    fn settle_opacity(&mut self) -> Result<(), String> {
        let v = if self.visible { 1.0 } else { 0.0 };
        let result = self.fade_to(v, 0.0);
        // The replacement device starts transparent. A failed restore must not
        // let the next show skip its visibility commit because the old pane was visible.
        if result.is_err() { self.visible = false; }
        result
    }

    fn make_visible(&mut self) -> Result<(), String> {
        self.make_visible_with(Self::fade_to, |pane| {
            if pane.on_screen {
                // Reverse a fade-out in place, without blinking the host window.
                let _ = unsafe { KillTimer(Some(pane.hwnd), FADE_TIMER) };
            } else {
                let w = pane.host.or(pane.window).unwrap_or(Rect { x: -4000, y: -4000, w: 64, h: 64 });
                // SAFETY: our window; its first frame and visibility animation are committed.
                unsafe { SetWindowPos(pane.hwnd, Some(HWND_TOPMOST), w.x, w.y, w.w, w.h,
                    SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW) }
                    .map_err(|e| format!("SetWindowPos show: {}", e.message()))?;
            }
            if pane.renderer == Renderer::DComp {
                unsafe { SetTimer(Some(pane.hwnd), CHECK_TIMER, CHECK_MS, None) };
            }
            Ok(())
        })
    }

    /// The visibility commit is separate from drawing. It must succeed before
    /// `visible` can acknowledge a frame, including a transparent first surface.
    fn make_visible_with(&mut self,
        fade: impl FnOnce(&mut Self, f32, f32) -> Result<(), String>,
        reveal: impl FnOnce(&mut Self) -> Result<(), String>,
    ) -> Result<(), String> {
        if self.visible { return Ok(()); }
        fade(self, 1.0, LOOK.fade_in_s)?;
        reveal(self)?;
        self.visible = true;
        self.on_screen = true;
        Ok(())
    }

    /// Fades the window out when requested. An immediate hide
    /// takes the HWND off screen before settling the compositor opacity.
    fn hide(&mut self, animate: bool) -> Result<(), String> {
        // SAFETY: our window's own timer.
        let _ = unsafe { KillTimer(Some(self.hwnd), CHECK_TIMER) };
        self.visible = false;
        if !self.on_screen {
            return Ok(());
        }
        if !animate {
            self.hide_now();
            return Ok(());
        }
        if let Err(error) = self.fade_to(0.0, LOOK.fade_out_s) {
            self.hide_now();
            return Err(error);
        }
        if self.fade.secs > 0.0 {
            let ms = (self.fade.secs * 1000.0).ceil() as u32 + 16;
            // SAFETY: our window's own timer.
            unsafe { SetTimer(Some(self.hwnd), FADE_TIMER, ms, None) };
        } else {
            self.hide_now();
        }
        Ok(())
    }

    /// The fade-out ended (or there is none): the window leaves the screen.
    fn hide_now(&mut self) {
        // SAFETY: our window; hiding has no activation side effects.
        unsafe {
            let _ = KillTimer(Some(self.hwnd), FADE_TIMER);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.on_screen = false;
        self.fade = geometry::Fade { from: 0.0, to: 0.0, secs: 0.0 };
        if let Some(Surface::DComp(d)) = &self.surface {
            let _ = d.fade(self.fade);
        }
    }

    fn destroy(&mut self) {
        self.backdrop = None;
        // SAFETY: our window on this thread.
        let _ = unsafe { DestroyWindow(self.hwnd) };
        self.surface = None;
    }
}

/// Draws; after a device loss recreates the devices (layered window if that fails) and draws again.
fn render<T>(pane: &mut Pane, fonts: &mut Fonts, shared: &Shared, draw: impl Fn(&mut Pane, &mut Fonts) -> Step<T>) -> Result<T, String> {
    match draw(pane, fonts) {
        Ok(drawn) => Ok(drawn),
        Err((step, error)) if is_device_loss(error.code()) || pane.lost() => {
            pane.recover(&format!("{step}: 0x{:08X}", error.code().0 as u32), shared)?;
            draw(pane, fonts).map_err(|(s, e)| format!("{s} after recovery: {}", e.message()))
        }
        Err((step, error)) => Err(format!("{step}: 0x{:08X} {}", error.code().0 as u32, error.message())),
    }
}

/// How the hint is drawn this time.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Line,
    Wrapped,
    Panel,
}

/// One drawing attempt of the hint. In the line it fits after the caret; longer, it wraps in a multi-line field and
/// goes to the panel in a single-line one.
/// `plate`: the plate under a hint in the line for the piece of the screen it covers, `None` for none.
fn fitted_face(fonts: &mut Fonts, request: &Request, font_size_px: Option<f32>) -> Step<Face> {
    let mut face = surface::at("font", fonts.request_face(request))?;
    if let Some(size_px) = font_size_px { face.size_px = size_px; }
    Ok(face)
}

struct WrappedLines {
    frame: Rect,
    first_x: i32,
    head: i32,
    lines: Vec<String>,
}

/// Widths and indents shared by hidden native-reservation planning and the visible renderer.
fn wrapped_lines(fonts: &mut Fonts, request: &Request, face: &Face, width_scale:f32, caret: Rect, screen: Rect) -> Step<WrappedLines> {
    let frame = intersect(request.field, screen);
    let (head, tail) = geometry::wrap_indents(frame.x, request.line.map(|l| l.x), request.dpi);
    let first_x = geometry::first_indent(caret, frame.x, request.dpi);
    let (first_cap, rest_cap) = ((frame.w - tail - first_x) as f32, (frame.w - head - tail) as f32);
    let mut measure_error = None;
    let lines = geometry::wrap_words(&request.text, first_cap, rest_cap, |piece| match fonts.lay_scaled(piece, face, None,width_scale) {
        Ok(l) => l.text.width,
        Err(e) => { measure_error = Some(e); f32::MAX }
    });
    if let Some(error) = measure_error { return Err(("text layout", error)); }
    Ok(WrappedLines { frame, first_x, head, lines })
}

/// `previous`: placement and wrapping of the picture on screen, if any; `vanish` runs before a paint that takes its
/// pixels away (another placement or wrapping, a moved host).
#[allow(clippy::too_many_arguments)]
fn draw_hint(pane: &mut Pane, fonts: &mut Fonts, request: &Request, background: Option<u8>, font_size_px: Option<f32>, font_width_scale:Option<f32>, plate: &dyn Fn(Rect,HWND) -> Result<Option<Plate>,String>, fades: &[crate::text_fade::Range], receipt: Option<&Presentation>, previous: Option<(Placement, bool)>, vanish: &dyn Fn()) -> Step<Drawn> {
    let caret = request.caret.filter(|_| request.font.is_some());
    let space_px = fonts.spaces.observe(request.field_id, request.caret, request.line_before.as_ref().map(|(_, text)| text.as_str()));
    let face = fitted_face(fonts, request, font_size_px)?;
    let width_scale=font_width_scale.unwrap_or(1.0);
    let (px, py) = request.caret.map_or(center(request.field), |c| (c.x, c.y));
    let screen = monitor_of(px, py);
    let mut laid = surface::at("text layout", fonts.lay_scaled(&request.text, &face, None,width_scale))?;
    let step = request.line_step.unwrap_or(laid.line.line.round() as i32);
    let field_bottom = geometry::bottom(request.field);
    // a wrapped hint's lines and how many of them are drawn
    let mut wrapped = None;
    let mode = match caret {
        Some(c) if request.placement == Placement::Inline => {
            let rest = (geometry::right(request.field) - (c.x + c.w)) as f32;
            if laid.text.width <= rest {
                Mode::Line
            } else if geometry::is_single_line(request.field.h, laid.line.line) {
                Mode::Panel
            } else {
                // only the lines above the field's bottom edge and above the field's own text on the
                // lines below the caret's; nothing visible left: the panel
                let lines = wrapped_lines(fonts, request, &face, width_scale, c, screen)?;
                let within = geometry::lines_within(c, laid.line, step, field_bottom, lines.lines.len());
                match geometry::wrapped_lines_shown(&lines.lines, within, request.free_lines_below) {
                    0 => Mode::Panel,
                    keep => {
                        wrapped = Some((lines, keep));
                        Mode::Wrapped
                    }
                }
            }
        }
        _ => Mode::Panel,
    };
    if mode == Mode::Panel {
        let wrap = geometry::mirror_wrap_width(request.field, screen, face.size_px, &LOOK);
        laid = surface::at("text layout", fonts.lay_scaled(geometry::mirror_text(&request.text), &face, Some(wrap),width_scale))?;
    }
    let theme = LOOK.theme(dark_theme());
    // the field's colour; without it grey by the background under the line, else by the Windows theme
    let (line_ink, ink_source) = LOOK.inline_ink(request.font.as_ref().and_then(|f| f.color), background, dark_theme());
    let ink = line_ink;
    if mode == Mode::Line && let Some(px) = space_px {
        surface::at("space advance", fonts.space_like_the_field(&mut laid, &request.text, &face, width_scale, px))?;
    }
    let mut more: Vec<Laid> = Vec::new();
    let mut line_ranges = Vec::new();
    let (placed, ink, origins) = match (mode, caret, wrapped) {
        (Mode::Line, Some(c), _) => (geometry::inline(c, face.size_px, laid.line, laid.text, &LOOK), ink, Vec::new()),
        (Mode::Wrapped, Some(c), Some((WrappedLines { frame, first_x, head, lines }, keep))) => {
            let mut offset = 0;
            for line in lines.iter().take(keep) {
                let len = line.encode_utf16().count() as u32;
                line_ranges.push((offset, len));
                offset += len;
                more.push(surface::at("text layout", fonts.lay_scaled(line, &face, None,width_scale))?);
            }
            let boxes: Vec<geometry::TextBox> = more.iter().map(|l| l.text).collect();
            let (placed, origins) = geometry::inline_wrapped(
                c,
                frame,
                first_x,
                head,
                step,
                face.size_px,
                request.dpi,
                laid.line,
                &boxes,
                &LOOK,
            );
            (placed, ink, origins)
        }
        _ => (
            geometry::mirror(request.caret, request.field, screen, face.size_px, request.dpi, laid.line, laid.text, &LOOK),
            theme.panel_text,
            Vec::new(),
        ),
    };
    let panel = mode == Mode::Panel;
    let lines: Vec<_> = more.iter().zip(origins.iter().copied()).zip(line_ranges)
        .map(|((l, origin), (start, len))| (&l.layout, origin, start, len)).collect();
    let text = if panel { geometry::mirror_text(&request.text) } else { &request.text };
    let text_len = text.encode_utf16().count() as u32;
    let text_start = request.text.encode_utf16().count() as u32 - text_len;
    // Each wrapped line has its own plate, so the first line's indent and the gaps after short lines remain clear.
    // Sampling only these visible fragments also keeps the already typed text out of the colour decision.
    let fragments = match mode {
        Mode::Line => geometry::inline_fragments(placed.window, [(placed.text_origin, laid.text)]),
        Mode::Wrapped => geometry::inline_fragments(placed.window, origins.iter().copied().zip(more.iter().map(|l| l.text))),
        Mode::Panel => Vec::new(),
    };
    let mut tint = None;
    for fragment in &fragments {
        tint = plate(fragment.on_screen(placed.window),pane.hwnd).map_err(|error|
            ("inline underlay",windows::core::Error::new(windows::core::HRESULT(0x80004005u32 as i32),error.as_str())))?;
        if tint.is_some() { break; }
    }
    let plates: Vec<_> = tint.into_iter().flat_map(|p| {
        let fill = match p {
            Plate::Black => Rgba::rgb(0, 0, 0),
            Plate::White => Rgba::rgb(0xFF, 0xFF, 0xFF),
        }.with_alpha(LOOK.inline_plate_alpha);
        fragments.iter().map(move |f| (fill, (f.x, f.y, f.x + f.w, f.y + f.h, dip_to_px(LOOK.inline_plate_corner_dip, request.dpi))))
    }).collect();
    let picture = Picture {
        layout: &laid.layout,
        width_scale,
        placed: &placed,
        ink,
        panel: panel.then(|| Panel { theme, corner: dip_to_px(LOOK.mirror_corner_dip, request.dpi) }),
        lines: &lines,
        text_range: (text_start, text_len),
        fades,
        plates: &plates,
    };
    let under = match (panel, placed.panel, LOOK.mirror_backdrop) {
        (true, Some(p), true) => {
            let s = placed.shadow.0 as f32;
            vec![(s, s, p.w as f32, p.h as f32, dip_to_px(LOOK.mirror_corner_dip, request.dpi))]
        }
        (false, _, true) => plates.iter().map(|&(_, (l, t, r, b, corner))| (l, t, r - l, b - t, corner)).collect(),
        _ => Vec::new(),
    };
    let placement = if panel { Placement::Mirror } else { Placement::Inline };
    if previous.is_some_and(|shape| shape != (placement, mode == Mode::Wrapped)) {
        // In the line, wrapped or in the panel: the words on screen move to another place.
        vanish();
    }
    let input_safe = mode != Mode::Panel
        || geometry::panel_input_safe(&placed, request.field, request.caret, request.line_before.as_ref().map(|(r, _)| *r));
    let mut paint = || pane.draw_over(placed.window, request.field, &|rt| surface::paint(rt, &picture), &under, vanish);
    match receipt {
        Some(receipt) => receipt.paint_hint(input_safe, paint).unwrap_or_else(||
            Err(("retired hint", windows::core::Error::from(windows::core::HRESULT(0x80004004u32 as i32)))))?,
        None => paint()?,
    }
    let painted = if mode == Mode::Wrapped && !origins.is_empty() {
        more.iter()
            .zip(origins.iter())
            .map(|(l, &(ox, oy))| Rect {
                x: placed.window.x + ox.floor() as i32,
                y: placed.window.y + oy.floor() as i32,
                w: l.text.width.ceil() as i32 + 1,
                h: l.text.height.ceil() as i32 + 1,
            })
            .collect()
    } else {
        vec![placed.window]
    };
    Ok(Drawn {
        window: placed.window,
        panel: placed.panel,
        baseline_y: placed.baseline_y,
        kind: placement,
        wrapped: mode == Mode::Wrapped,
        input_safe,
        substituted: laid.substituted,
        guess: fonts.last_guess.clone(),
        ink: (!panel).then_some((line_ink, ink_source)),
        painted,
    })
}

/// The plate the screen under `area` asks for ([`crate::pixel::plate_under`]), with `own` (where our hint is still
/// painted) left out; `None` when it cannot be decided (the capture failed, the piece is mostly our own hint).
fn plate_under(area: Rect, own: &[Rect]) -> Option<Option<Plate>> {
    capture_plate(area,own).ok().flatten()
}

fn capture_plate(area: Rect, own: &[Rect]) -> Result<Option<Option<Plate>>,String> {
    if area.w <= 0 || area.h <= 0 {
        return Ok(None);
    }
    let plan = CapturePlan { area: ScreenRect { x: area.x, y: area.y, w: area.w, h: area.h }, masks: Vec::new(), scale: 1 };
    let shot = writepilot_screen::capture(&plan).map_err(|error|format!("inline background capture: {error}"))?;
    let masks: Vec<Rect> = own.iter().map(|r| Rect { x: r.x - area.x, y: r.y - area.y, ..*r }).collect();
    Ok(crate::pixel::plate_under(&crate::pixel::gray_from_bgra(&shot.bgra), shot.width as usize, shot.height as usize, &masks))
}

fn affinity_of(hwnd: HWND) -> Result<WINDOW_DISPLAY_AFFINITY,String> {
    let mut affinity = 0;
    unsafe { GetWindowDisplayAffinity(hwnd,&mut affinity) }.map_err(|error|format!("GetWindowDisplayAffinity: {error}"))?;
    Ok(WINDOW_DISPLAY_AFFINITY(affinity))
}

/// Exclude only our own pane from capture, without hiding it on the monitor, and restore
/// the actual previous flag before returning or publishing the replacement frame.
fn capture_without_hint<T>(
    hwnd: HWND,
    pending: &std::cell::Cell<Option<(HWND, WINDOW_DISPLAY_AFFINITY)>>,
    capture: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let prior = affinity_of(hwnd)?;
    let (excluded,why) = capture_affinity(true);
    if excluded != WDA_EXCLUDEFROMCAPTURE {
        return Err(why.unwrap_or_else(||"capture exclusion is unavailable".into()));
    }
    let restore = std::cell::Cell::new(None);
    let result = crate::capture_scope::with_exclusion(prior.0,excluded.0,
        &|flag|set_affinity(hwnd,WINDOW_DISPLAY_AFFINITY(flag)),
        &|| unsafe { DwmFlush() }.map_err(|error| format!("capture exclusion DwmFlush: {error}")),
        capture, &restore);
    if let Some(flag) = restore.get() { pending.set(Some((hwnd,WINDOW_DISPLAY_AFFINITY(flag)))); }
    result
}

/// `a` clipped to `b`; `a` itself when they do not overlap (the field's frame is kept then).
fn intersect(a: Rect, b: Rect) -> Rect {
    let (l, t) = (a.x.max(b.x), a.y.max(b.y));
    let (r, btm) = (geometry::right(a).min(geometry::right(b)), geometry::bottom(a).min(geometry::bottom(b)));
    if r > l && btm > t { Rect { x: l, y: t, w: r - l, h: btm - t } } else { a }
}

/// One drawing attempt of the list: the system message font, emoji in `Look::list_emoji_family`.
fn draw_list(pane: &mut Pane, fonts: &mut Fonts, request: &ListRequest) -> Step<ListDrawn> {
    // the strip where the user dragged it, on the monitor holding that point, at that monitor's DPI; at the caret
    // when no monitor holds it
    let pinned = if request.strip {
        let mut place = STRIP_PLACE.get();
        let at = place.request(request.at);
        STRIP_PLACE.set(place);
        geometry::strip_monitor(at, monitor_holding)
    } else {
        None
    };
    let dpi = pinned.and_then(|(at, _)| dpi_at(at.0, at.1)).unwrap_or(request.dpi);
    let face = Face::system(dpi, LOOK.list_font_scale);
    let emoji_face = Face { family: LOOK.list_emoji_family.into(), ..face.clone() };
    // the strip's place numbers are small
    let number_face = Face::system(dpi, LOOK.list_font_scale * LOOK.strip_number_scale);
    let lead_face = if request.emoji { &emoji_face } else if request.strip { &number_face } else { &face };
    let mark_side = (face.size_px * LOOK.strip_mark_em).round();
    let mut laid = Vec::with_capacity(request.rows.len());
    for row in &request.rows {
        let lead = surface::at("text layout", fonts.lay(&row.lead, lead_face, None))?;
        let main_face = if row.emoji { &emoji_face } else { &face };
        let main = surface::at("text layout", fonts.lay(if row.mark { "" } else { &row.main }, main_face, None))?;
        laid.push((lead, main));
    }
    let line = match laid.first() {
        Some((_, main)) => main.line,
        None => surface::at("text layout", fonts.lay(" ", &face, None))?.line,
    };
    let sizes: Vec<ListItemSize> = laid
        .iter()
        .zip(&request.rows)
        .map(|((l, m), row)| ListItemSize { lead: l.text.width, main: if row.mark { mark_side } else { m.text.width }, narrow: request.strip && row.mark })
        .collect();
    let screen = pinned.map_or_else(|| monitor_of(request.anchor.x, request.anchor.y), |(_, m)| m);
    let placed = if request.strip {
        geometry::strip(request.anchor, pinned.map(|(at, _)| at), screen, face.size_px, dpi, line, &sizes, &LOOK)
    } else {
        geometry::list(request.anchor, screen, face.size_px, request.dpi, line, &sizes, &LOOK)
    };
    let marks: Vec<bool> = request.rows.iter().map(|r| r.mark).collect();
    let emoji_main: Vec<bool> = request.rows.iter().map(|r| r.emoji).collect();
    let cells: Vec<(Cell, Cell)> = laid
        .iter()
        .map(|(l, m)| {
            (Cell { layout: &l.layout, baseline: l.text.baseline }, Cell { layout: &m.layout, baseline: m.text.baseline })
        })
        .collect();
    let picture = ListPicture {
        placed: &placed,
        items: &cells,
        emoji: request.emoji,
        selected: request.selected,
        theme: LOOK.theme(dark_theme()),
        corner: dip_to_px(LOOK.list_corner_dip, request.dpi),
        item_corner: dip_to_px(LOOK.list_item_corner_dip, request.dpi),
        marks: &marks,
        emoji_main: &emoji_main,
        mark_side,
        look: &LOOK,
    };
    // The same blur as under the mirror panel, clipped to the list's panel.
    let under: Vec<backdrop::Shape> = if LOOK.mirror_backdrop {
        let s = placed.shadow.0 as f32;
        vec![(s, s, placed.panel.w as f32, placed.panel.h as f32, picture.corner)]
    } else { Vec::new() };
    pane.draw_over(placed.window, request.anchor, &|rt| surface::paint_list(rt, &picture), &under, &|| {})?;
    let w = placed.window;
    Ok(ListDrawn {
        window: w,
        panel: placed.panel,
        items: placed.items.iter().map(|r| Rect { x: w.x + r.x, y: w.y + r.y, ..*r }).collect(),
        above: placed.above,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Which {
    Hint,
    List,
}

struct State {
    shared: Arc<Shared>,
    fonts: Fonts,
    hint: Pane,
    last: Option<Request>,
    drawn: Option<Drawn>,
    rendered_hint: Option<(u64, PresentationKind)>,
    /// The last successful DWM fence still covers both panes until another draw.
    input_pixels_cleared: bool,
    list: Pane,
    last_list: Option<ListRequest>,
    list_drawn: Option<ListDrawn>,
    icon: HWND,
    icon_surface: Layered,
    icon_rect: Option<Rect>,
    /// The baseline fitted to the screen and the outcome for the shown hint.
    fitter: fit::Fitter,
    fit: Option<crate::pixel::Outcome>,
    /// The last decision on the plate under the hint in the line.
    plate: Option<Plate>,
    /// A failed temporary-affinity restore must finish before another hint can be shown.
    capture_restore: Option<(HWND,WINDOW_DISPLAY_AFFINITY)>,
    /// Where the last hint was painted ([`Drawn::painted`]), kept while it fades out after a hide.
    painted: Vec<Rect>,
    text_fade: crate::text_fade::TextFade,
}

const HINT_CLASS: PCWSTR = w!("WritePilotHint");
const LIST_CLASS: PCWSTR = w!("WritePilotList");
const ICON_CLASS: PCWSTR = w!("WritePilotIcon");
const HIT_CLASS: PCWSTR = w!("WritePilotStripPlace");

fn register(class: PCWSTR, proc_: WNDPROC) {
    // SAFETY: static class name, a system-ABI window procedure; a second registration in the process fails harmlessly.
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        let wc = WNDCLASSW {
            lpfnWndProc: proc_,
            hInstance: instance.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
    }
}

fn create_window(class: PCWSTR, ex: WINDOW_EX_STYLE) -> windows::core::Result<HWND> {
    // SAFETY: the class is registered on this process; the window is created hidden on this thread, which pumps it.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        CreateWindowExW(ex, class, w!(""), WS_POPUP, -4000, -4000, 64, 64, None, None, Some(instance.into()), None)
    }
}

/// Click-through, never activated, topmost, no taskbar button.
fn hint_style(renderer: Renderer) -> WINDOW_EX_STYLE {
    let base = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
    match renderer {
        Renderer::DComp => base | WS_EX_NOREDIRECTIONBITMAP,
        Renderer::Layered => base,
    }
}

/// A hint-style window of `class` and its surface.
fn pane_window(class: PCWSTR, renderer: Renderer) -> Step<(HWND, Option<Surface>)> {
    let hwnd = surface::at("CreateWindowExW", create_window(class, hint_style(renderer)))?;
    let made = match renderer {
        Renderer::DComp => {
            // SAFETY: a layered window without a redirection bitmap still needs its layered attributes once, or DWM
            // never shows it.
            surface::at("SetLayeredWindowAttributes", unsafe {
                SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)
            })
            .and_then(|()| DComp::create(hwnd, true))
            .map(Surface::DComp)
        }
        Renderer::Layered => Layered::create(D2D1_RENDER_TARGET_TYPE_DEFAULT).map(Surface::Layered),
    };
    match made {
        Ok(surface) => Ok((hwnd, Some(surface))),
        Err(error) => {
            // SAFETY: the window was created above on this thread.
            let _ = unsafe { DestroyWindow(hwnd) };
            Err(error)
        }
    }
}

type CommandTx = Arc<Mutex<(mpsc::Sender<(Command, Instant)>, u64)>>;

/// Queues a command for the overlay thread and wakes it. Returns the command count before it.
fn send(tx: &CommandTx, thread_id: u32, command: Command) -> u64 {
    send_checked(tx,thread_id,command).0
}

fn send_checked(tx: &CommandTx, thread_id: u32, command: Command) -> (u64,bool) {
    let (before,queued) = {
        let mut tx = tx.lock().unwrap_or_else(|e| e.into_inner());
        let before = tx.1;
        tx.1 += 1;
        let queued = tx.0.send((command, Instant::now())).is_ok();
        (before,queued)
    };
    // SAFETY: a private message without payload to the overlay thread, whose queue exists before `start` returns.
    let woke = queued && unsafe { PostThreadMessageW(thread_id, WAKE, WPARAM(0), LPARAM(0)) }.is_ok();
    (before,woke)
}

fn revoke_presentations(shared: &Shared) {
    let mut presentations = shared.presentations.lock().unwrap_or_else(|error|error.into_inner());
    for receipt in presentations.1.iter_mut() { if let Some(receipt) = receipt.take() { receipt.revoke(); } }
}

/// The hint pixels on screen may be gone: the lineage of the newest hint receipt stops vouching for them. Every older
/// lineage was broken when a receipt that does not continue it took its place.
fn break_hint_lineage(shared: &Shared) {
    let presentations = shared.presentations.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(receipt) = presentations.1[0].as_ref() { receipt.retract_shown(); }
}

fn queue_input_clearance(tx: &CommandTx, thread_id: u32, shared: &Shared) -> InputClearance {
    revoke_presentations(shared);
    let receipt = InputClearance::pending();
    if shared.retired_pixels_cleared.load(std::sync::atomic::Ordering::Acquire) {
        receipt.complete(true);
        return receipt;
    }
    let command = Command::ClearForInput(crate::input_clearance::ClearInputCommand(receipt.clone()));
    if !send_checked(tx,thread_id,command).1 { receipt.fail(); }
    receipt
}

/// Clonable input-clearance producer for a native worker, independent of Overlay's receiver.
#[derive(Clone)]
pub struct InputClearHandle {
    tx: CommandTx,
    thread_id: u32,
    shared: Arc<Shared>,
}

impl InputClearHandle {
    /// Keyboard fast path: atomics and a thread message only. No tx/frame mutex,
    /// native input hold, renderer wait, DwmFlush or broad hint/list revocation.
    pub fn request_panel_for_input(&self, generation: u64) -> bool {
        self.shared.input_panel.request(generation, |generation| unsafe {
            PostThreadMessageW(self.thread_id, CLEAR_INPUT_PANEL, WPARAM(generation as usize), LPARAM(0)).is_ok()
        })
    }
    pub fn clear_for_input(&self) -> InputClearance {
        queue_input_clearance(&self.tx,self.thread_id,&self.shared)
    }

    /// The exact renderer generation completed WinRT rundown, independent of its pixel-clear fence.
    pub fn dispatcher_rundown_complete(&self) -> bool {
        self.shared.dispatcher_rundown_complete.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// Shows the icon at a chosen place from any thread ([`Overlay::icon_handle`]).
#[derive(Clone)]
pub struct IconHandle {
    tx: CommandTx,
    thread_id: u32,
}

impl IconHandle {
    /// The icon at `spot` (physical pixels, one of [`icon_spots`]) at the monitor DPI.
    pub fn show_icon_at(&self, spot: Rect, dpi: u32) -> u64 {
        send(&self.tx, self.thread_id, Command::ShowIconAt(spot, dpi))
    }

    /// Hides the icon (no free place at the field).
    pub fn hide_icon(&self) -> u64 {
        send(&self.tx, self.thread_id, Command::HideIcon)
    }
}

/// The places the icon may take at `field` on any monitor and inside the top-level window of `hwnd` (the field's window),
/// in the order they are tried ([`geometry::icon_spots`]).
pub fn icon_spots(field: Rect, hwnd: isize, dpi: u32) -> Vec<Rect> {
    let window = writepilot_screen::root_frame(HWND(hwnd as *mut core::ffi::c_void))
        .map(|r| Rect { x: r.x, y: r.y, w: r.w, h: r.h });
    // a place counts as on the screen when the monitor nearest its centre holds it wholly (monitors do not overlap):
    // any monitor, not only the field's
    let on_monitor = |r: Rect| {
        let (x, y) = center(r);
        let m = monitor_of(x, y);
        r.x >= m.x && r.y >= m.y && r.x + r.w <= m.x + m.w && r.y + r.h <= m.y + m.h
    };
    geometry::icon_spots_on(field, on_monitor, window, dpi, &LOOK)
}

/// The monitor containing the point, physical pixels.
fn monitor_of(x: i32, y: i32) -> Rect {
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: plain queries; cbSize is set.
    let ok = unsafe { GetMonitorInfoW(MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST), &mut info) }.as_bool();
    let r = info.rcMonitor;
    if ok { Rect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top } } else { Rect { x, y, w: 1, h: 1 } }
}

/// The monitor holding the point, `None` when none does.
fn monitor_holding(x: i32, y: i32) -> Option<Rect> {
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: plain queries; cbSize is set; a null monitor is not queried.
    let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
    if monitor.is_invalid() || !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return None;
    }
    let r = info.rcMonitor;
    Some(Rect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top })
}

/// Effective DPI of the monitor holding the point.
fn dpi_at(x: i32, y: i32) -> Option<u32> {
    let (mut dx, mut dy) = (0u32, 0u32);
    // SAFETY: plain queries into locals; a null monitor is not queried.
    let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
    if monitor.is_invalid() || unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }.is_err() || dx == 0 {
        return None;
    }
    Some(dx)
}

/// Alt is physically held down now (the same query as the icon's Alt-click): the caller of an Alt-click waits for
/// its release before typing the plain `Tab`, which would otherwise reach the application as Alt+Tab.
pub fn alt_held() -> bool {
    // SAFETY: plain query of the physical key state.
    unsafe { GetAsyncKeyState(VK_MENU.0 as i32) < 0 }
}

/// The first Windows build where `WDA_EXCLUDEFROMCAPTURE` hides a window from capture (Windows 10 2004).
const EXCLUDE_FROM_CAPTURE_BUILD: u32 = 19041;

/// `CurrentBuildNumber` of Windows (the registry tells the true build to any process, with or without a manifest).
fn windows_build() -> Option<u32> {
    let mut buf = [0u16; 16];
    let mut size = std::mem::size_of_val(&buf) as u32;
    // SAFETY: the buffer is `size` bytes of UTF-16.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion"),
            w!("CurrentBuildNumber"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
    };
    if status.is_err() {
        return None;
    }
    String::from_utf16_lossy(&buf).trim_end_matches('\0').trim().parse().ok()
}

/// The affinity for «hidden from capture» on this Windows, or why there is none.
fn capture_affinity(hidden: bool) -> (WINDOW_DISPLAY_AFFINITY, Option<String>) {
    if !hidden {
        return (WDA_NONE, None);
    }
    match windows_build() {
        Some(b) if b >= EXCLUDE_FROM_CAPTURE_BUILD => (WDA_EXCLUDEFROMCAPTURE, None),
        Some(b) => (WDA_NONE, Some(format!("Windows build {b}: WDA_EXCLUDEFROMCAPTURE needs {EXCLUDE_FROM_CAPTURE_BUILD} (Windows 10 2004)"))),
        None => (WDA_NONE, Some("the Windows build could not be read".into())),
    }
}

fn set_affinity(hwnd: HWND, affinity: WINDOW_DISPLAY_AFFINITY) -> Result<(), String> {
    // SAFETY: a top-level window of this process and thread.
    unsafe { SetWindowDisplayAffinity(hwnd, affinity) }.map_err(|e| format!("SetWindowDisplayAffinity: {}", e.message()))
}

/// Windows apps theme: `AppsUseLightTheme` = 0 is dark. The mirror panel, the list and the icon follow it.
pub fn dark_theme() -> bool {
    let mut value = 1u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: the value buffer is a u32 of `size` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    status.is_ok() && value == 0
}

fn center(r: Rect) -> (i32, i32) {
    (r.x + r.w / 2, r.y + r.h / 2)
}

impl State {
    fn create(preferred: Renderer, shared: Arc<Shared>) -> Result<State, StartError> {
        shared.retired_pixels_cleared.store(false, std::sync::atomic::Ordering::Release);
        register(HINT_CLASS, Some(hint_proc));
        register(LIST_CLASS, Some(hint_proc));
        register(ICON_CLASS, Some(icon_proc));
        register(HIT_CLASS, Some(hit_proc));
        create_hit_windows();
        let fonts = Fonts::new().map_err(|e| start_error("DWriteCreateFactory", e))?;
        let mut hint = Pane::create(HINT_CLASS, preferred, true, &shared)?;
        // The list window takes the hint window's drawing method: a fallback found for one holds for the other.
        let mut list = match Pane::create(LIST_CLASS, hint.renderer, false, &shared) {
            Ok(list) => list,
            Err(error) => {
                hint.destroy();
                return Err(error);
            }
        };
        // The icon takes the mouse on its own pixels (no WS_EX_TRANSPARENT) and is never activated.
        let made = create_window(ICON_CLASS, WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST)
            .map_err(|e| start_error("CreateWindowExW icon", e))
            .and_then(|icon| match Layered::create(D2D1_RENDER_TARGET_TYPE_SOFTWARE) {
                Ok(surface) => Ok((icon, surface)),
                Err((s, e)) => {
                    // SAFETY: the window was created just above on this thread.
                    let _ = unsafe { DestroyWindow(icon) };
                    Err(start_error(s, e))
                }
            });
        let (icon, icon_surface) = match made {
            Ok(made) => made,
            Err(error) => {
                hint.destroy();
                list.destroy();
                return Err(error);
            }
        };
        Ok(State {
            shared,
            fonts,
            hint,
            last: None,
            drawn: None,
            rendered_hint: None,
            input_pixels_cleared: false,
            list,
            last_list: None,
            list_drawn: None,
            icon,
            icon_surface,
            icon_rect: None,
            fitter: fit::Fitter::new(),
            plate: None,
            capture_restore: None,
            fit: None,
            painted: Vec::new(),
            text_fade: crate::text_fade::TextFade::default(),
        })
    }

    /// One hidden frame of each window, off screen, before the overlay is reported ready.
    fn probe_frame(&mut self) -> Result<(), String> {
        let request = Request { field_id: 0,
            text: "probe".into(),
            caret: Some(Rect { x: -4000, y: -4000, w: 1, h: 40 }),
            field: Rect { x: -4000, y: -4000, w: 1000, h: 40 },
            dpi: 96,
            font: Some(crate::FieldFont { family: "Segoe UI".into(), size_pt: 11.0, weight: 400, italic: false, color: None, guessed: false }),
            placement: Placement::Inline,
            line: None,
            line_before: None,
            line_step: None,
            pixel_fit: None,
            free_lines_below: None,
        };
        render(&mut self.hint, &mut self.fonts, &self.shared, |p, f| draw_hint(p, f, &request, None, None, None, &|_,_| Ok(None), &[], None, None, &|| {}))?;
        let list = ListRequest {
            rows: vec![ListRow { lead: "1".into(), main: "probe".into(), mark: false, emoji: false }],
            selected: Some(0),
            emoji: false,
            strip: false,
            anchor: Rect { x: -4000, y: -4000, w: 1, h: 40 },
            dpi: 96,
            at: None,
            ticket: 0,
        };
        render(&mut self.list, &mut self.fonts, &self.shared, |p, f| draw_list(p, f, &list)).map(|_| ())
    }

    fn set_status(&self, f: impl FnOnce(&mut Status)) {
        set_status(&self.shared, f);
    }

    fn pane(&mut self, which: Which) -> &mut Pane {
        match which {
            Which::Hint => &mut self.hint,
            Which::List => &mut self.list,
        }
    }

    fn has_last(&self, which: Which) -> bool {
        match which {
            Which::Hint => self.last.is_some(),
            Which::List => self.last_list.is_some(),
        }
    }

    /// Placement and wrapping of the hint picture on screen.
    fn on_screen_shape(&self) -> Option<(Placement, bool)> {
        self.drawn.as_ref().filter(|_| self.hint.on_screen).map(|drawn| (drawn.kind, drawn.wrapped))
    }

    /// Draws the last content of the window again (after a recovery, on the hardware device); one attempt.
    fn redraw(&mut self, which: Which) -> Result<(), String> {
        let drawn = match which {
            Which::Hint => {
                let Some(request) = self.last.clone() else { return Ok(()) };
                let background = self.fit.as_ref().and_then(|f| f.background);
                let font_size_px = self.fit.as_ref().and_then(|f| f.font_size_px);
                let font_width_scale = self.fit.as_ref().and_then(|f| f.font_width_scale);
                let plate = self.plate;
                let fades = self.text_fade.ranges(Instant::now(), Duration::from_secs_f32(LOOK.fade_in_s));
                let previous = self.on_screen_shape();
                let shared = self.shared.clone();
                render(&mut self.hint, &mut self.fonts, &self.shared,
                    |p, f| draw_hint(p, f, &request, background, font_size_px,font_width_scale, &|_,_| Ok(plate), &fades, None,
                        previous, &|| break_hint_lineage(&shared))).map(|d| {
                    self.painted = d.painted.clone();
                    self.drawn = Some(d);
                })
            }
            Which::List => {
                let Some(request) = self.last_list.clone() else { return Ok(()) };
                draw_list(&mut self.list, &mut self.fonts, &request).map(|d| self.list_drawn = Some(d))
                    .map_err(|(s, e)| format!("{s}: {}", e.message()))
            }
        };
        drawn
    }

    fn fit_request(&mut self, request: Request) -> Result<(Request, Option<crate::pixel::Outcome>), String> {
        self.restore_capture_affinity()?;
        let own: &[Rect] = if self.hint.on_screen { &self.painted } else { &[] };
        let hwnd = self.hint.hwnd;
        let restore = std::cell::Cell::new(None);
        let fitted = self.fitter.apply_with_short_row_capture(&mut self.fonts, request, own, |fit::MaskedShortRow(plan)| {
            capture_without_hint(hwnd, &restore, || writepilot_screen::capture(plan)
                .map_err(|error| format!("capture: {}", error.message())))
                .map_err(|error| format!("the short source row is masked: {error}"))
        });
        if let Some(pending) = restore.get() { self.capture_restore = Some(pending); }
        self.restore_capture_affinity()?;
        Ok(fitted)
    }

    /// Fits and lays out the request without changing visible content or its presentation receipt.
    fn plan_wrap(&mut self, request: Request) -> Result<WrapPlan, String> {
        if request.placement != Placement::Inline || request.text.is_empty() {
            return Err("wrap planning needs an inline suggestion".into());
        }
        let required = request.pixel_fit.is_some_and(|fit| fit.required);
        let (request, fit) = self.fit_request(request)?;
        if required && !fit.as_ref().is_some_and(|fit| fit.reliable) {
            return Err("wrap planning needs reliable field font calibration".into());
        }
        let caret = request.caret.filter(|_| request.font.is_some()).ok_or("wrap planning needs caret and font")?;
        let size = fit.as_ref().and_then(|fit| fit.font_size_px);
        let width_scale=fit.as_ref().and_then(|f|f.font_width_scale).unwrap_or(1.0);
        let face = fitted_face(&mut self.fonts, &request, size).map_err(|(step,error)| format!("{step}: {error}"))?;
        let laid = self.fonts.lay_scaled(&request.text, &face, None,width_scale).map_err(|error| format!("text layout: {error}"))?;
        let rest = (geometry::right(request.field) - caret.x - caret.w) as f32;
        let lines = if laid.text.width <= rest { 1 } else {
            wrapped_lines(&mut self.fonts, &request, &face,width_scale, caret, monitor_of(caret.x,caret.y))
                .map_err(|(step,error)| format!("{step}: {error}"))?.lines.len()
        };
        Ok(WrapPlan {
            lines: u32::try_from(lines).map_err(|_| "wrap line count exceeds u32")?, font_size_px: face.size_px,
            font: crate::FieldFont { family: face.family, size_pt: face.size_px * 72.0 / request.dpi as f32,
                weight: face.weight, italic: face.italic, color: None, guessed: false },
            font_width_scale: width_scale,
        })
    }

    /// `Ok(true)`: a frame was drawn (the commands' outcomes tell `publish` whether to count a frame).
    fn show(&mut self, request: Request) -> Result<bool, String> {
        self.show_with_receipt(request, None)
    }

    fn show_with_receipt(&mut self, request: Request, receipt: Option<&Presentation>) -> Result<bool, String> {
        self.input_pixels_cleared = false;
        // The fit comes first and the hint is drawn once, already where the field's text is.
        let (request, fit) = self.fit_request(request)?;
        let now = Instant::now();
        let duration = Duration::from_secs_f32(LOOK.fade_in_s);
        self.text_fade.discard_finished(now, duration);
        if self.hint.visible && self.last.as_ref().is_some_and(|last| last.field == request.field) {
            self.text_fade.update(&request.text);
        } else {
            self.text_fade.reset(&request.text);
        }
        let fades = self.text_fade.ranges(now, duration);
        let own_now = if self.hint.on_screen { self.painted.clone() } else { Vec::new() };
        let background = fit.as_ref().and_then(|f| f.background);
        let font_size_px = fit.as_ref().and_then(|f| f.font_size_px);
        let font_width_scale=fit.as_ref().and_then(|f|f.font_width_scale);
        // the plate goes with the screenshots of the fit; our own hint still painted under the new one
        // leaves the last decision
        let screen_aware = request.pixel_fit.is_some();
        let decided = std::cell::Cell::new(if screen_aware { self.plate } else { None });
        let restore = std::cell::Cell::new(None);
        let sampling_failed = std::cell::Cell::new(false);
        let changed_field = self.last.as_ref().is_some_and(|last| last.field != request.field || last.dpi != request.dpi);
        let sample = |r: Rect, hwnd: HWND| -> Result<Option<Plate>,String> {
            if !screen_aware {
                return Ok(None);
            }
            // Already-excluded panes are absent from this capture; masking their rectangles
            // would unnecessarily discard the real pixels underneath them.
            let excluded = affinity_of(hwnd).is_ok_and(|flag|flag == WDA_EXCLUDEFROMCAPTURE);
            if let Some(d) = plate_under(r, if excluded { &[] } else { &own_now }) {
                decided.set(d);
            } else if (decided.get().is_some() || changed_field) && !own_now.is_empty() {
                match capture_without_hint(hwnd, &restore, || capture_plate(r, &[])) {
                    Ok(Some(d)) => decided.set(d),
                    Ok(None) => {}, // still no full-confidence sample, never infer an even background
                    Err(error) => { sampling_failed.set(true); return Err(error); }
                }
            }
            Ok(decided.get())
        };
        let previous = self.on_screen_shape();
        let shared = self.shared.clone();
        let rendered = render(&mut self.hint, &mut self.fonts, &self.shared, |p, f| draw_hint(p, f, &request, background, font_size_px,font_width_scale, &sample, &fades, receipt,
            previous, &|| break_hint_lineage(&shared)));
        if let Some(pending) = restore.get() { self.capture_restore = Some(pending); }
        self.restore_capture_affinity()?;
        let drawn = match rendered {
            Ok(drawn) => drawn,
            Err(error) => {
                if sampling_failed.get() { self.hide_failed_capture(); }
                return Err(error);
            }
        };
        // A continuation that superseded this frame during its paint does not withdraw it: these pixels are on
        // screen and their acknowledgement confirms its lineage. Revocation and failure still do.
        if receipt.is_some_and(Presentation::withdrawn) {
            return Err("hint retired after paint; visibility was not acknowledged".into());
        }
        self.text_fade.presented(Instant::now());
        self.plate = decided.get();
        let why = self.hint.backdrop_error.clone();
        set_status(&self.shared, |s| s.backdrop_unavailable = why);
        self.last = Some(request);
        self.painted = drawn.painted.clone();
        self.drawn = Some(drawn);
        self.fit = fit;
        if !fades.is_empty() {
            // SAFETY: a timer on our window, consumed on its own message thread; stopped once all spans are opaque.
            unsafe { SetTimer(Some(self.hint.hwnd), TEXT_FADE_TIMER, 16, None); }
        }
        self.hint.make_visible().map(|()| true)
    }

    fn animate_text(&mut self) {
        let now = Instant::now();
        let duration = Duration::from_secs_f32(LOOK.fade_in_s);
        self.text_fade.discard_finished(now, duration);
        let finished = self.text_fade.ranges(now, duration).is_empty();
        if finished || !self.hint.visible {
            // SAFETY: our window's animation timer.
            let _ = unsafe { KillTimer(Some(self.hint.hwnd), TEXT_FADE_TIMER) };
        }
        if self.hint.visible {
            let outcome = self.redraw(Which::Hint).map(|()| true);
            self.publish(outcome, now, false);
        }
    }

    fn hide_hint(&mut self, animate: bool) -> Result<bool, String> {
        // SAFETY: our window's own text-animation timer.
        let _ = unsafe { KillTimer(Some(self.hint.hwnd), TEXT_FADE_TIMER) };
        self.text_fade.reset("");
        let hidden = self.hint.hide(animate);
        self.plate = None;
        self.last = None;
        self.drawn = None;
        self.fit = None;
        hidden.map(|()| false)
    }

    fn clear_panel_for_input(&mut self, generation: u64) -> Result<bool, String> {
        if !self.hint.visible
            || self.rendered_hint != Some((generation, PresentationKind::Hint))
            || self.drawn.as_ref().is_none_or(|drawn| drawn.kind != Placement::Mirror) {
            return Ok(false);
        }
        let retired = {
            // A newer pending generation already owns the hint: never revoke it
            // using a delayed message from the older hook snapshot.
            let presentations = self.shared.presentations.lock().unwrap_or_else(|e| e.into_inner());
            self.shared.input_panel.retire_rendered(generation, presentations.1[0].as_ref())
        };
        if !retired {
            return Ok(false);
        }
        self.hide_hint(false)?;
        self.rendered_hint = None;
        Ok(false)
    }

    fn clear_for_input(&mut self) -> Result<(), String> {
        revoke_presentations(&self.shared);
        if self.input_pixels_cleared { return Ok(()); }
        self.hide_hint(false)?;
        self.hide_list()?;
        if self.list.on_screen { self.list.hide_now(); }
        // ShowWindow(SW_HIDE) alone is asynchronous with respect to DWM. A successful
        // flush is the fence after which the acceptance worker may mutate the native field.
        unsafe { DwmFlush() }.map_err(|error| format!("input clearance DwmFlush: {error}"))?;
        self.input_pixels_cleared = true;
        revoke_presentations(&self.shared);
        self.rendered_hint = None;
        Ok(())
    }

    /// The list window; a list without items is hidden.
    fn show_list(&mut self, request: ListRequest) -> Result<bool, String> {
        self.end_strip_drag();
        self.input_pixels_cleared = false;
        if request.rows.is_empty() {
            return self.hide_list();
        }
        let drawn = match render(&mut self.list, &mut self.fonts, &self.shared, |p, f| draw_list(p, f, &request)) {
            Ok(drawn) => drawn,
            Err(error) => {
                // no click windows over places the strip may no longer show
                place_hit_windows(&[]);
                return Err(error);
            }
        };
        if let Some(why) = self.list.backdrop_error.clone() {
            set_status(&self.shared, |s| s.backdrop_unavailable = Some(format!("list: {why}")));
        }
        let strip = request.strip;
        STRIP_TICKET.set(request.ticket);
        let places = drawn.items.clone();
        STRIP_DRAWN.set(strip.then_some((drawn.panel, drawn.window, self.list.hwnd)));
        self.last_list = Some(request);
        self.list_drawn = Some(drawn);
        let shown = self.list.make_visible().map(|()| true);
        // over each place of the strip, above the list window, a window that takes its clicks; none elsewhere
        place_hit_windows(if strip && shown.is_ok() { &places } else { &[] });
        shown
    }

    /// The dragged strip was dropped: drawn again at its new place. Its windows were moved by the drag, so the list
    /// pane forgets where its host was and places it anew.
    /// A strip not drawn again goes whole (window and click windows), and its presentation is revoked, so the loop
    /// stops giving its digits to the keys, as for a list that failed to show.
    fn strip_dropped(&mut self) {
        self.list.host = None;
        if let Some(request) = self.last_list.clone().filter(|r| r.strip && self.list.visible) {
            if let Err(error) = self.show_list(request) {
                let _ = self.hide_list();
                let mut presentations = self.shared.presentations.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(receipt) = presentations.1[1].take() { receipt.revoke(); }
                drop(presentations);
                if let Ok(mut frame) = self.shared.frame.lock() {
                    frame.error = Some(error);
                }
            }
        }
    }

    /// A redraw or a hide while the strip is dragged ends the drag without a drop (`StripPress::end_drag`): the
    /// windows the drag moved are placed anew by the request, the list window too (its host is forgotten).
    fn end_strip_drag(&mut self) {
        if STRIP_PRESS.with(|press| press.borrow_mut().end_drag()) {
            DRAG_WINDOWS.with(|cell| cell.borrow_mut().clear());
            self.list.host = None;
            // SAFETY: plain call; only a click window of this thread holds the capture, and its WM_CAPTURECHANGED
            // finds the drag already ended.
            let _ = unsafe { ReleaseCapture() };
        }
    }

    fn hide_list(&mut self) -> Result<bool, String> {
        self.end_strip_drag();
        STRIP_DRAWN.set(None);
        place_hit_windows(&[]);
        let hidden = self.list.hide(true);
        self.last_list = None;
        self.list_drawn = None;
        hidden.map(|()| false)
    }

    /// After a recovery onto WARP: back to the hardware device once it can be created again (WARP draws on the
    /// processor). The old devices go first (one composition target per window), then the last content is drawn.
    /// `None`: nothing was tried.
    fn try_hardware(&mut self, which: Which) -> Option<Result<bool, String>> {
        let has_last = self.has_last(which);
        let pane = self.pane(which);
        if !pane.warp() || pane.hardware_tried.elapsed() < HARDWARE_RETRY {
            return None;
        }
        pane.hardware_tried = Instant::now();
        if !has_last || !surface::hardware_available() {
            return None;
        }
        if which == Which::Hint { break_hint_lineage(&self.shared); }
        let pane = self.pane(which);
        pane.backdrop = None;
        pane.backdrop_error = None;
        pane.surface = None;
        let made = DComp::create(pane.hwnd, false).or_else(|_| DComp::create(pane.hwnd, true));
        Some(match made {
            Ok(dcomp) => {
                pane.surface = Some(Surface::DComp(dcomp));
                pane.settle_opacity().and_then(|()| self.redraw(which).map(|()| true))
            }
            Err((s, e)) => Err(format!("{s}: {}", e.message())),
        })
    }

    /// The device check of a window's timer: a lost device is recreated and the last content drawn again. Published
    /// only when it drew or failed, and not as a command.
    fn check_device(&mut self, hwnd: HWND) {
        let started = Instant::now();
        let which = if hwnd == self.list.hwnd { Which::List } else { Which::Hint };
        if !self.pane(which).visible {
            return;
        }
        let outcome = if !self.pane(which).lost() {
            match self.try_hardware(which) {
                Some(outcome) => outcome,
                None => return,
            }
        } else {
            if !self.has_last(which) {
                return;
            }
            let shared = self.shared.clone();
            self.pane(which)
                .recover("device check", &shared)
                .and_then(|()| self.redraw(which).map_err(|e| format!("{e} after recovery")))
                .and_then(|()| self.pane(which).make_visible().map(|()| true))
        };
        self.publish(outcome, started, false);
    }

    /// The next drawing of the hint window fails as after a device loss (redrawn at once if shown); a shown list
    /// goes through the same at once. With only the list shown the hint window is left alone.
    fn simulate(&mut self) -> Result<bool, String> {
        if self.hint.visible || !self.list.visible {
            self.hint.simulate = true;
        }
        let mut drew = false;
        if let Some(request) = self.last.clone().filter(|_| self.hint.visible) {
            let background = self.fit.as_ref().and_then(|f| f.background);
            let font_size_px = self.fit.as_ref().and_then(|f| f.font_size_px);
            let font_width_scale = self.fit.as_ref().and_then(|f| f.font_width_scale);
            let plate = self.plate;
            let fades = self.text_fade.ranges(Instant::now(), Duration::from_secs_f32(LOOK.fade_in_s));
            let previous = self.on_screen_shape();
            let shared = self.shared.clone();
            let drawn = render(&mut self.hint, &mut self.fonts, &self.shared, |p, f| draw_hint(p, f, &request, background, font_size_px,font_width_scale, &|_,_| Ok(plate), &fades, None,
                previous, &|| break_hint_lineage(&shared)))?;
            self.drawn = Some(drawn);
            self.hint.make_visible()?;
            drew = true;
        }
        if let Some(request) = self.last_list.clone().filter(|_| self.list.visible) {
            self.list.simulate = true;
            let drawn = render(&mut self.list, &mut self.fonts, &self.shared, |p, f| draw_list(p, f, &request))?;
            self.list_drawn = Some(drawn);
            self.list.make_visible()?;
            drew = true;
        }
        Ok(drew)
    }

    fn show_icon(&mut self, field: Rect, dpi: u32) -> Result<bool, String> {
        let (cx, cy) = center(field);
        self.draw_icon(geometry::icon(field, monitor_of(cx, cy), dpi, &LOOK), dpi)
    }

    /// The icon in the rectangle `r`, physical pixels.
    fn draw_icon(&mut self, r: Rect, dpi: u32) -> Result<bool, String> {
        let border = dip_to_px(LOOK.icon_border_dip, dpi).round().max(1.0);
        let corner = dip_to_px(LOOK.icon_corner_dip, dpi);
        let theme = LOOK.theme(dark_theme());
        let mut result = self.icon_surface.icon(self.icon, r, border, corner, theme, &LOOK);
        if let Err((_, error)) = &result
            && is_device_loss(error.code())
        {
            result = self.icon_surface.recreate().and_then(|()| self.icon_surface.icon(self.icon, r, border, corner, theme, &LOOK));
        }
        result.map_err(|(s, e)| format!("icon {s}: {}", e.message()))?;
        // SAFETY: our window; shown without activation, position set by UpdateLayeredWindow.
        unsafe {
            SetWindowPos(
                self.icon,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
            )
        }
        .map_err(|e| format!("SetWindowPos icon: {}", e.message()))?;
        self.icon_rect = Some(r);
        Ok(false)
    }

    /// A window's fade-out ended: hidden now, unless it was shown again meanwhile.
    fn fade_done(&mut self, hwnd: HWND) {
        for pane in [&mut self.hint, &mut self.list] {
            if pane.hwnd == hwnd && !pane.visible {
                pane.hide_now();
            } else if pane.hwnd == hwnd {
                // SAFETY: our window's own timer.
                let _ = unsafe { KillTimer(Some(pane.hwnd), FADE_TIMER) };
            }
        }
    }

    /// Every window of the overlay in or out of capture, at once.
    fn hide_from_capture(&mut self, hidden: bool) -> Result<bool, String> {
        let (affinity, why) = capture_affinity(hidden);
        self.hint.affinity = affinity;
        self.list.affinity = affinity;
        let mut failed = None;
        for hwnd in [self.hint.hwnd, self.list.hwnd, self.icon] {
            match set_affinity(hwnd, affinity) {
                Ok(()) if hwnd == self.hint.hwnd => self.capture_restore = None,
                Ok(()) => {},
                Err(error) => failed = Some(error),
            }
        }
        let note = failed.clone().or(why);
        set_status(&self.shared, |s| s.capture_exclusion_unavailable = note);
        failed.map_or(Ok(false), Err)
    }

    fn hide_failed_capture(&mut self) {
        let _ = unsafe { KillTimer(Some(self.hint.hwnd),TEXT_FADE_TIMER) };
        self.text_fade.reset("");
        self.hint.visible = false;
        self.hint.hide_now();
        self.last = None; self.drawn = None; self.fit = None; self.plate = None;
        let mut presentations = self.shared.presentations.lock().unwrap_or_else(|error|error.into_inner());
        if let Some(receipt) = presentations.1[0].take() { receipt.revoke(); }
    }

    fn restore_capture_affinity(&mut self) -> Result<(),String> {
        let Some((hwnd,prior)) = self.capture_restore else { return Ok(()) };
        if hwnd != self.hint.hwnd { self.capture_restore = None; return Ok(()); }
        let restored = set_affinity(hwnd,prior).and_then(|()|unsafe { DwmFlush() }.map_err(|error|format!("capture affinity restore flush: {error}")));
        match restored {
            Ok(()) => { self.capture_restore = None; Ok(()) },
            Err(error) => { self.hide_failed_capture(); Err(error) },
        }
    }

    fn hide_icon(&mut self) -> Result<bool, String> {
        // SAFETY: our window.
        let _ = unsafe { ShowWindow(self.icon, SW_HIDE) };
        self.icon_rect = None;
        Ok(false)
    }

    /// Makes the outcome visible to `Overlay`. `drew` (`Ok(true)`): a hint or list frame reached the screen; only such frames
    /// count in `Status::frames` and set the frame time (from `sent`: the command, or the start of the device check
    /// that redrew). `command`: the outcome of a caller's command, counted in `Frame::count` with its error.
    fn publish(&self, outcome: Result<bool, String>, sent: Instant, command: bool) {
        let panel = self.rendered_hint.filter(|(_, kind)| *kind == PresentationKind::Hint)
            .filter(|_| self.hint.visible && self.drawn.as_ref().is_some_and(|drawn| !drawn.input_safe))
            .map(|(generation, _)| generation);
        self.shared.input_panel.publish(panel);
        if !command && outcome.is_err() {
            // Device checks and animation redraws are not commands. Their failure must
            // still invalidate the acknowledged surface, even if an icon succeeds later.
            let presentations = self.shared.presentations.lock().unwrap_or_else(|e| e.into_inner());
            for receipt in presentations.1.iter().flatten() { receipt.fail(); }
        }
        let now = Instant::now();
        let drew = outcome.as_ref().is_ok_and(|&drew| drew);
        if let Ok(mut frame) = self.shared.frame.lock() {
            if command {
                frame.count += 1;
                frame.at = Some(now);
                frame.error = outcome.as_ref().err().cloned();
            }
            frame.visible = self.hint.visible;
            frame.hint_presentation = self.rendered_hint;
            frame.icon = self.icon_rect;
            frame.hint_hwnd = self.hint.hwnd.0 as usize;
            frame.list_hwnd = self.list.hwnd.0 as usize;
            frame.icon_hwnd = self.icon.0 as usize;
            let l = self.list_drawn.as_ref();
            frame.list_window = l.map(|l| l.window);
            frame.list_panel = l.map(|l| l.panel);
            frame.list_items = l.map(|l| l.items.clone()).unwrap_or_default();
            frame.list_above = l.is_some_and(|l| l.above);
            frame.list_visible = self.list.visible;
            frame.list_renderer = Some(self.list.renderer);
            let d = self.drawn.as_ref();
            frame.window = d.map(|d| d.window);
            frame.panel = d.and_then(|d| d.panel);
            frame.baseline_y = d.map_or(0, |d| d.baseline_y);
            frame.kind = d.map(|d| d.kind);
            frame.wrapped = d.is_some_and(|d| d.wrapped);
            frame.input_safe = d.is_some_and(|d| d.input_safe);
            frame.guess = d.and_then(|d| d.guess.clone());
            frame.font_substituted = d.is_some_and(|d| d.substituted);
            frame.fit = d.and(self.fit.clone());
            frame.ink = d.and_then(|d| d.ink);
        }
        self.shared.changed.notify_all();
        self.set_status(|s| {
            s.renderer = self.hint.renderer;
            s.warp = self.hint.warp();
            if drew {
                s.frames += 1;
                s.last_frame_ms = Some(now.saturating_duration_since(sent).as_secs_f64() * 1000.0);
                s.last_frame_at = Some(now);
            }
            s.last_error = outcome.err();
        });
    }

    fn destroy(&mut self) {
        self.shared.input_panel.publish(None);
        revoke_presentations(&self.shared);
        // SAFETY: our windows on this thread.
        let _ = unsafe { DestroyWindow(self.icon) };
        HIT_WINDOWS.with(|cell| {
            for hwnd in cell.borrow_mut().drain(..) {
                // SAFETY: as above.
                let _ = unsafe { DestroyWindow(hwnd) };
            }
        });
        self.hint.destroy();
        self.list.destroy();
        let gone = [self.icon, self.hint.hwnd, self.list.hwnd].iter()
            .all(|hwnd| !unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(*hwnd)) }.as_bool());
        if gone && unsafe { DwmFlush() }.is_ok() {
            // A retained native worker may outlive Overlay's receiver and COM
            // rundown. It may clear its source only after this visual fence.
            self.shared.retired_pixels_cleared.store(true, std::sync::atomic::Ordering::Release);
        } else {
            set_status(&self.shared, |status| status.last_error = Some("renderer retirement has no verified pixel clearance".into()));
        }
    }
}

// SAFETY: called by Win32 with the system ABI; returns constants or forwards to DefWindowProcW.
unsafe extern "system" fn hint_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // The overlay sizes and places its windows itself in physical pixels: the suggested rectangle is ignored.
        WM_DPICHANGED | WM_DESTROY => LRESULT(0),
        // SAFETY: unhandled messages are forwarded unchanged.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// One click window per place of the strip: layered with opacity 1/255, so it takes the mouse but
/// shows nothing, never activated; created hidden. A window that cannot be created leaves its place without clicks.
fn create_hit_windows() {
    HIT_WINDOWS.with(|cell| {
        let mut windows = cell.borrow_mut();
        while windows.len() < HIT_WINDOWS_MAX {
            let Ok(hwnd) = create_window(HIT_CLASS, WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST) else { break };
            // SAFETY: a window of this thread, created just above.
            let _ = unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA) };
            windows.push(hwnd);
        }
    });
}

/// Puts the click windows over `places` (screen pixels, in place order) and hides the rest. A press whose place moves
/// or goes away lets the mouse go and chooses nothing.
fn place_hit_windows(places: &[Rect]) {
    if STRIP_PRESS.with(|press| press.borrow_mut().place(places)) {
        // SAFETY: plain call; only a click window of this thread holds the capture. Its WM_CAPTURECHANGED finds the
        // press already ended.
        let _ = unsafe { ReleaseCapture() };
    }
    HIT_WINDOWS.with(|cell| {
        for (i, &hwnd) in cell.borrow().iter().enumerate() {
            // SAFETY: windows of this thread; placing and hiding them activates nothing.
            unsafe {
                match places.get(i) {
                    Some(r) => {
                        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), r.x, r.y, r.w, r.h, SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW);
                    }
                    None => {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                }
            }
        }
    });
}

// SAFETY: as `hint_proc`; a left click on a place's click window is reported as that place's row: the press takes
// the mouse (the window is still never activated), the release over the same place chooses it, so neither the press
// nor the release reaches the field under the strip.
unsafe extern "system" fn hit_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN => {
            let row = HIT_WINDOWS.with(|cell| cell.borrow().iter().position(|&h| h == hwnd));
            let pointer = cursor();
            let drawn = STRIP_DRAWN.get();
            let origin = drawn.map_or(pointer, |(panel, _, _)| (panel.x, panel.y));
            let pressed = row.is_some_and(|row| STRIP_PRESS.with(|press| {
                let mut press = press.borrow_mut();
                press.press(row, pointer, origin);
                press.is_pressed()
            }));
            if pressed {
                PRESSED_TICKET.set(STRIP_TICKET.get());
                // where the windows a drag moves are now: the list window, then the click windows
                let mut windows: Vec<HWND> = drawn.map(|(_, _, list)| list).into_iter().collect();
                HIT_WINDOWS.with(|cell| windows.extend(cell.borrow().iter().copied()));
                let at: Vec<(HWND, RECT)> = windows
                    .into_iter()
                    .filter_map(|h| {
                        let mut r = RECT::default();
                        // SAFETY: windows of this thread and a local rectangle.
                        unsafe { GetWindowRect(h, &mut r) }.is_ok().then_some((h, r))
                    })
                    .collect();
                DRAG_WINDOWS.with(|cell| *cell.borrow_mut() = at);
                // SAFETY: a window of this thread under the pressed button.
                unsafe { SetCapture(hwnd) };
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            // SAFETY: plain queries.
            let threshold = unsafe { (GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) };
            let pointer = cursor();
            let Some(want) = STRIP_PRESS.with(|press| press.borrow_mut().motion(pointer, threshold)) else { return LRESULT(0) };
            let Some((panel, window, _)) = STRIP_DRAWN.get() else { return LRESULT(0) };
            // the strip stays whole on the monitor under the pointer, its shadow included
            let at = geometry::pin(want, monitor_of(pointer.0, pointer.1), panel.w, geometry::bottom(window) - panel.y);
            STRIP_PRESS.with(|press| press.borrow_mut().moved_to(at));
            let (dx, dy) = (at.0 - panel.x, at.1 - panel.y);
            DRAG_WINDOWS.with(|cell| {
                for &(h, r) in cell.borrow().iter() {
                    // SAFETY: windows of this thread; moving them activates nothing and keeps their order.
                    let _ = unsafe { SetWindowPos(h, None, r.left + dx, r.top + dy, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER) };
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if !STRIP_PRESS.with(|press| press.borrow().is_pressed()) {
                return LRESULT(0);
            }
            // the point is in the client pixels of the window holding the capture, which may be outside it
            let (x, y) = ((lp.0 & 0xFFFF) as u16 as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32);
            let mut client = RECT::default();
            // SAFETY: a window of this thread and a local rectangle.
            let inside = unsafe { GetClientRect(hwnd, &mut client) }.is_ok()
                && x >= client.left && x < client.right && y >= client.top && y < client.bottom;
            let over = if inside { HIT_WINDOWS.with(|cell| cell.borrow().iter().position(|&h| h == hwnd)) } else { None };
            let released = STRIP_PRESS.with(|press| press.borrow_mut().release(over));
            // SAFETY: plain call; the press has ended above, so WM_CAPTURECHANGED finds nothing to cancel.
            let _ = unsafe { ReleaseCapture() };
            match released {
                crate::strip_click::Release::Chose(row) => CLICK_SINK.with(|cell| {
                    if let Some(shared) = cell.borrow().as_ref() {
                        shared.list_clicks.lock().unwrap_or_else(|e| e.into_inner()).push((PRESSED_TICKET.get(), row));
                    }
                }),
                crate::strip_click::Release::Moved(at) => strip_drop(at),
                crate::strip_click::Release::Nothing => {}
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if let Some(at) = STRIP_PRESS.with(|press| press.borrow_mut().cancel()) {
                strip_drop(at);
            }
            LRESULT(0)
        }
        WM_DPICHANGED | WM_DESTROY => LRESULT(0),
        // SAFETY: unhandled messages are forwarded unchanged.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// The pointer, physical screen pixels.
fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    // SAFETY: a local point.
    let _ = unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

/// The dragged strip was dropped with its panel at `at`: it stays there (drawn again there at once) and the place is
/// reported to be saved.
fn strip_drop(at: (i32, i32)) {
    DRAG_WINDOWS.with(|cell| cell.borrow_mut().clear());
    let mut place = STRIP_PLACE.get();
    place.drop_at(at);
    STRIP_PLACE.set(place);
    CLICK_SINK.with(|cell| {
        if let Some(shared) = cell.borrow().as_ref() {
            shared.strip_moves.lock().unwrap_or_else(|e| e.into_inner()).push(at);
        }
    });
    // SAFETY: plain call; the message goes to this thread's own queue.
    let _ = unsafe { PostThreadMessageW(GetCurrentThreadId(), STRIP_DROPPED, WPARAM(0), LPARAM(0)) };
}

// SAFETY: as `hint_proc`; button presses are reported through the thread's channel.
unsafe extern "system" fn icon_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
            let keys = wp.0 as u32;
            // The physical state: this thread gets no keyboard messages, so its own key state (GetKeyState) never
            // sees Alt. Alt-click means a plain Tab.
            // SAFETY: plain query of the physical key state.
            let alt = unsafe { GetAsyncKeyState(VK_MENU.0 as i32) } < 0;
            let click = IconClick {
                button: if msg == WM_LBUTTONDOWN { Button::Left } else { Button::Right },
                shift: keys & MK_SHIFT != 0,
                ctrl: keys & MK_CONTROL != 0,
                alt,
            };
            ICON_EVENTS.with(|cell| {
                if let Some(tx) = cell.borrow().as_ref() {
                    let _ = tx.send(click);
                }
            });
            LRESULT(0)
        }
        WM_DPICHANGED | WM_DESTROY => LRESULT(0),
        // SAFETY: unhandled messages are forwarded unchanged.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}


#[cfg(test)]
mod visibility_commit_tests {
    use super::*;

    #[test]
    fn closed_input_channel_is_cleared_only_with_this_renderers_retirement_proof() {
        let shared = Shared { frame: Mutex::new(Frame::default()), presentations: Mutex::new((0, [None, None])),
            input_panel: crate::panel_input::PanelInput::default(),
            list_clicks: Mutex::new(Vec::new()),
            strip_moves: Mutex::new(Vec::new()),
            changed: Condvar::new(), retired_pixels_cleared: std::sync::atomic::AtomicBool::new(false),
            dispatcher_rundown_complete: std::sync::atomic::AtomicBool::new(false),
            status: Mutex::new(Status { renderer: Renderer::Layered, warp: false, fallback_reason: None,
                device_losses: 0, device_recreations: 0, frames: 0, last_frame_ms: None, last_frame_at: None,
                last_error: None, backdrop_unavailable: None, capture_exclusion_unavailable: None }) };
        let (sender, receiver) = mpsc::channel();
        let tx = Arc::new(Mutex::new((sender, 0)));
        drop(receiver);
        assert_eq!(queue_input_clearance(&tx, 0, &shared).status(), crate::InputClearanceStatus::Failed);
        shared.retired_pixels_cleared.store(true, std::sync::atomic::Ordering::Release);
        assert_eq!(queue_input_clearance(&tx, 0, &shared).status(), crate::InputClearanceStatus::Cleared);
    }

    #[test]
    fn wrap_plan_ignores_current_height_without_showing_a_pane() {
        fn send_sync<T: Send+Sync>() {}
        send_sync::<InputClearHandle>();
        let overlay = Overlay::start(Renderer::Layered).expect("hidden layered overlay");
        let mut request = Request { field_id: 0, text: "many words ".repeat(15),
            caret: Some(Rect { x: 140, y: 100, w: 1, h: 24 }),
            field: Rect { x: 100, y: 100, w: 260, h: 24 }, dpi: 96,
            font: Some(crate::FieldFont { family: "Segoe UI".into(), size_pt: 18.0,
                weight: 400, italic: false, color: None, guessed: false }),
            placement: Placement::Inline, line: None, line_before: None, line_step: None, pixel_fit: None, free_lines_below: None };
        let before = overlay.status().frames;
        let plan = overlay.plan_wrap(request.clone()).recv_timeout(Duration::from_secs(3)).unwrap().unwrap();
        assert!(plan.lines > 1, "a one-line composer must plan the entire future wrap");
        assert!(plan.font_size_px > 0.0);
        assert!(!overlay.frame().visible);
        assert_eq!(overlay.status().frames,before,"planning cannot publish a painted frame");
        request.pixel_fit = Some(crate::PixelFit { range: crate::FitRange::Field, required: true });
        assert!(overlay.plan_wrap(request).recv_timeout(Duration::from_secs(3)).unwrap().is_err(),
            "required calibration without a visual prefix cannot guess reservation height");
        assert!(!overlay.frame().visible);
    }

    #[test]
    fn failed_first_visibility_commit_cannot_acknowledge_a_drawn_surface() {
        // No window or graphics device is needed: drawing already succeeded, but
        // the separately injected compositor visibility Commit fails before ShowWindow.
        let mut pane = Pane {
            class: PCWSTR::null(), main: true, renderer: Renderer::DComp,
            hwnd: HWND::default(), surface: None, visible: false, window: None,
            host: None, simulate: false, hardware_tried: Instant::now(),
            backdrop: None, backdrop_error: None, affinity: WDA_NONE,
            fade: geometry::Fade { from: 0.0, to: 0.0, secs: 0.0 },
            fade_at: Instant::now(), on_screen: false,
        };
        let receipt = Presentation::pending(1, PresentationKind::Hint);
        receipt.stage();
        let result = pane.make_visible_with(|_, _, _| Err("visibility Commit failed".into()),
            |_| panic!("a failed opacity commit cannot reveal the host"));
        receipt.complete(result.is_ok() && pane.visible);
        assert_eq!(result, Err("visibility Commit failed".into()));
        assert!(!pane.visible);
        assert!(!pane.on_screen);
        assert_eq!(receipt.status(), crate::PresentationStatus::Failed);
        // Positive control: the same staged first-surface path acknowledges only
        // after both visibility commit and host reveal succeed.
        let success = Presentation::pending(2, PresentationKind::Hint);
        success.stage();
        let result = pane.make_visible_with(|_, _, _| Ok(()), |_| Ok(()));
        success.complete(result.is_ok() && pane.visible);
        assert_eq!(success.status(), crate::PresentationStatus::Visible);
    }
}
