//! The Rewrite window (`Ctrl+D`): a compact window at the selection that shows
//! the variant as it is written, the quick actions and the field of the own instruction.
//!
//! - What it shows is [`writepilot_core::rewrite_view::View`], built from the events of the main-process loop
//!   ([`receive`]); the window process (`ui\WritePilot.UI.exe`) draws the view it gets in the event
//!   `rewrite` and asks for actions with the commands below. The loop is reached only through [`RewriteActions`]
//!   ([`RewriteWindow::connect`]).
//! - The window belongs to the window process; it reports its handle in [`rewrite_ready`], and this process places,
//!   sizes, shows and hides it by that handle, always without activation, so neither the showing nor a click on a
//!   button takes the focus from the application with the text. A click in the field of
//!   the own instruction lets the window process take the focus itself; it says so with [`rewrite_take_focus`].
//!   Sending the instruction or `Esc` there gives the focus back to the window that was in front at `Ctrl+D`
//!   ([`rewrite_return_focus`]; the window process first allows this process to the foreground).
//! - Asked for with `show rewrite` at the first Rewrite; kept hidden between Rewrites so the next one shows at once.
//!   Whether a long-hidden window is destroyed is the window process's affair.
//! - Shown once, at its place and of its size: a Rewrite waits hidden until the page has drawn its view
//!   and reported the height ([`rewrite_resize`] with the view's `seq`), at most [`SHOW_WITHOUT_HEIGHT`]. While shown it
//!   grows from the edge next to the selection in one move ([`rewrite_view::place`]); moved by the user (dragged by an
//!   empty place, [`rewrite_start_drag`]) it only changes its height there until the next Rewrite.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use windows::Win32::Foundation::{GetLastError, HWND, LPARAM, POINT, RECT, SetLastError, WIN32_ERROR, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput, SetFocus,
    VK_LMENU, VK_MENU,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, GUITHREADINFO, GetClientRect, GetForegroundWindow, GetGUIThreadInfo, GetWindowRect, GetWindowThreadProcessId, HWND_TOPMOST, IsChild,
    IsGUIThread, IsWindow, PostMessageW, SET_WINDOW_POS_FLAGS, SPI_GETFOREGROUNDLOCKTIMEOUT, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW, SW_HIDE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SetForegroundWindow, SetWindowPos, ShowWindow, WM_SYSCOMMAND,
};
use writepilot_core::rewrite::{Action, Skills};
pub use writepilot_core::rewrite_view::Event;
use writepilot_core::rewrite_view::{self, Change, View};
use writepilot_core::suggest::Rect;
use writepilot_runtime::RewriteOwnership;

use crate::host::App;
use crate::runtime_link::ToWindow;
use crate::{lock, log_line};

/// The window's name in `show`.
pub const LABEL: &str = "rewrite";
/// Width in logical points; the height follows the page ([`rewrite_resize`]) between the two bounds.
const WIDTH: f64 = 440.0;
const MIN_HEIGHT: f64 = 120.0;
const MAX_HEIGHT: f64 = 440.0;
/// Height until the window process reports its own.
const START_HEIGHT: f64 = 184.0;
/// How often the view goes to the page while it changes: the variant comes token by token.
const EMIT_EVERY: Duration = Duration::from_millis(30);
/// The longest a Rewrite waits for the page's height before it shows with the height it has (a page that never reports
/// must not keep the window away).
const SHOW_WITHOUT_HEIGHT: Duration = Duration::from_millis(400);
/// Giving the focus back ([`give_focus_back`]): the source is watched this often, at least this long (an application
/// restores its focus a little after it comes forward) and at most this long.
const SETTLE_STEP: Duration = Duration::from_millis(15);
const SETTLE_MIN: Duration = Duration::from_millis(150);
const SETTLE_MAX: Duration = Duration::from_millis(450);
/// `WM_SYSCOMMAND` `SC_MOVE | HTCAPTION`: the window moves with the mouse as if dragged by its title.
const SC_DRAG_MOVE: usize = 0xF012;

/// What the window asks of the main-process loop. The loop's `Runtime` implements it.
pub trait RewriteActions: Send + Sync {
    /// A quick action or the own instruction: a new variant of the same text.
    fn action(&self, action: Action, skills: Skills, auto_apply: bool, ownership: RewriteOwnership);
    /// Replace the text in the application with the variant (`Enter`, the button «Replace»).
    fn accept(&self, session: u64, revision: u64);
    /// Close without replacing (`Esc`, the button «Close»); the source text stays untouched. `false` when no loop
    /// runs to take it: then nothing will close the window but the window itself.
    fn cancel(&self, session: u64) -> bool;
    /// The user is in the field of the own instruction (`true`): `Enter`, `Tab` and `Esc` are the window's there, not
    /// the loop's; `false` once the field is left.
    fn focus(&self, session: u64, in_window: bool);
}

/// The state of the Rewrite window, shared by the loop's thread, the commands of the page and the pump.
pub struct RewriteWindow {
    view: Mutex<View>,
    /// Increases with every change of the view the page has not seen yet.
    version: AtomicU64,
    actions: Mutex<Option<Arc<dyn RewriteActions>>>,
    ownership: Mutex<Option<RewriteOwnership>>,
    /// The page of the window runs and listens.
    page_ready: AtomicBool,
    /// The height of the page's content in logical points.
    height: Mutex<f64>,
    /// The window in front at `Ctrl+D` (the application with the text), to give the focus back to.
    source: Mutex<Option<isize>>,
    /// The window that had the keyboard focus inside it at `Ctrl+D` (the field's own window, or the source itself).
    source_focus: Mutex<Option<isize>>,
    /// The focus is on its way back to the source ([`rewrite_return_focus`]): the loop is told that the window's field
    /// lost the focus only once the source has it again; a `blur` of the page meanwhile does not tell it earlier.
    returning: AtomicBool,
    /// When the window was hidden; `None` while shown.
    hidden_at: Mutex<Option<Instant>>,
    /// A Rewrite waits to show until the page reports the height of its view (since when; the page ready).
    pending: Mutex<Option<Instant>>,
    /// The window's top-left corner as this process put it last (physical pixels); another one means the user moved it.
    placed: Mutex<Option<(i32, i32)>>,
    /// The window of the window process the Rewrite is drawn in ([`rewrite_ready`]).
    hwnd: Mutex<Option<isize>>,
}

pub type Rewrite = Arc<RewriteWindow>;

impl RewriteWindow {
    pub fn new() -> Rewrite {
        Arc::new(RewriteWindow {
            view: Mutex::new(View::default()),
            version: AtomicU64::new(0),
            actions: Mutex::new(None),
            ownership: Mutex::new(None),
            page_ready: AtomicBool::new(false),
            height: Mutex::new(START_HEIGHT),
            source: Mutex::new(None),
            source_focus: Mutex::new(None),
            returning: AtomicBool::new(false),
            hidden_at: Mutex::new(None),
            pending: Mutex::new(None),
            placed: Mutex::new(None),
            hwnd: Mutex::new(None),
        })
    }

    /// The one place where the loop hands its side over: from then on the window's actions go to it.
    pub fn connect(&self, actions: Arc<dyn RewriteActions>) {
        *lock(&self.actions) = Some(actions);
    }

    fn actions(&self) -> Result<Arc<dyn RewriteActions>, String> {
        lock(&self.actions).clone().ok_or_else(|| "the main-process loop is not connected to the Rewrite window".to_string())
    }

    fn changed(&self) {
        self.version.fetch_add(1, Ordering::SeqCst);
    }

    fn revoke(&self) {
        if let Some(owner) = lock(&self.ownership).take() {
            owner.active.store(false, Ordering::SeqCst);
        }
    }
}

fn shared(app: &App) -> Rewrite {
    app.shell().rewrite.clone()
}

/// An event of the main-process loop: the window changes, shows or hides accordingly. Callable from any thread.
pub fn receive(app: &App, event: Event) {
    let rw = shared(app);
    let started = matches!(event, Event::Started { .. });
    let change = {
        let mut view = lock(&rw.view);
        if let Event::Started { session_id, .. } = &event {
            if *session_id < view.session_id { return; }
            rw.revoke();
        }
        if let Event::Restarted { session_id, revision } = &event {
            if *session_id == view.session_id && *revision > view.revision { rw.revoke(); }
        }
        let change = view.apply(event);
        if change == Change::Hide { rw.revoke(); }
        change
    };
    match change {
        Change::None => return,
        Change::Show => {
            if started {
                let source = foreground_of_other_process(app.ui_pid());
                *lock(&rw.source) = source;
                *lock(&rw.source_focus) = source.and_then(focus_in);
            }
            rw.changed();
            show(app, &rw);
        }
        Change::Update => rw.changed(),
        Change::Hide => {
            rw.changed();
            hide(app, &rw);
        }
    }
}

/// What the main-process loop tells the window (`runtime_link::to_window`). Callable from any thread.
pub fn from_loop(app: &App, signal: ToWindow) {
    match signal {
        ToWindow::Event(e) => receive(app, e),
        ToWindow::Restart { session_id, revision } => receive(app, Event::Restarted { session_id, revision }),
        ToWindow::Close => close_here(app, &shared(app), None),
        ToWindow::CloseSession(session_id) => close_here(app, &shared(app), Some(session_id)),
        // The page acts on the key as on a click; a key for another session is not its own.
        ToWindow::Key(key) => {
            let rw = shared(app);
            let session_id = { let view = lock(&rw.view); view.open.then_some(view.session_id) };
            if let Some(session_id) = session_id {
                // `Tab` resting on Edit with AI or the instruction field makes the window process ask for the focus;
                // this process, which caught the key, lends it the right to the foreground first, as
                // it took the focus itself when the window was its own.
                if let Some(pid) = app.ui_pid() {
                    // SAFETY: plain calls; a refusal only means the window may not get the focus (checked there).
                    let (allowed, err) = unsafe {
                        SetLastError(WIN32_ERROR(0));
                        (AllowSetForegroundWindow(pid).is_ok(), GetLastError().0)
                    };
                    log_line(app, json!({"event": "rewrite_focus", "step": "allow_ui", "key": key, "allowed": allowed, "error": err,
                        "thread": unsafe { GetCurrentThreadId() }, "front_pid": front_pid()}));
                }
                app.emit("rewrite_key", json!({"session_id": session_id, "key": key}));
            }
        }
    }
}

/// Closes the view at once (when `session` is given, only a view of that session). Used when the loop says so and when
/// no loop can take the close: the window must never stay open without a session behind it.
fn close_here(app: &App, rw: &Rewrite, session: Option<u64>) {
    let change = {
        let mut view = lock(&rw.view);
        if session.is_some_and(|id| id != view.session_id) { return; }
        rw.revoke();
        view.close()
    };
    if change == Change::Hide {
        rw.changed();
        hide(app, rw);
    }
}

/// The window process is gone (its pipe broke or it exited): a Rewrite open now has no window to show it
/// or to take its keys, so it is cancelled as by «Close» (the source text stays untouched) and the window handle of the
/// dead process is forgotten. A second call for the same loss finds nothing open.
pub fn ui_gone(app: &App) {
    let rw = shared(app);
    *lock(&rw.hwnd) = None;
    rw.page_ready.store(false, Ordering::SeqCst);
    let session = { let view = lock(&rw.view); view.open.then_some(view.session_id) };
    let Some(session) = session else { return };
    log_line(app, json!({"event": "rewrite_window", "window_process_gone": true}));
    cancel_open_view(app, &rw, session);
    // the loop's close comes later; closed here too, so a second call and the keys meanwhile find no open view
    close_here(app, &rw, Some(session));
}

/// `Esc`, «Close» or Alt+F4 with the view open: the loop releases the source and restores the caret, then tells the
/// window to close; with no loop to take it the view closes here.
fn cancel_open_view(app: &App, rw: &Rewrite, session: u64) {
    rw.revoke();
    let delivered = rw.actions().is_ok_and(|actions| actions.cancel(session));
    if !delivered { close_here(app, rw, Some(session)); }
}

/// The window with the keyboard focus in the thread of the top-level window `top` (`top` itself or a window inside it).
fn focus_in(top: isize) -> Option<isize> {
    let top = HWND(top as *mut core::ffi::c_void);
    let mut gui = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    // SAFETY: plain calls with a window handle and a local structure.
    unsafe {
        let tid = GetWindowThreadProcessId(top, None);
        if tid == 0 || GetGUIThreadInfo(tid, &mut gui).is_err() || gui.hwndFocus.0.is_null() { return None; }
        (gui.hwndFocus == top || IsChild(top, gui.hwndFocus).as_bool()).then_some(gui.hwndFocus.0 as isize)
    }
}

/// The window in front unless it is one of WritePilot's own processes (then the earlier source stays).
fn foreground_of_other_process(ui: Option<u32>) -> Option<isize> {
    // SAFETY: plain calls; the pid out pointer is a local.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        (pid != std::process::id() && Some(pid) != ui).then_some(fg.0 as isize)
    }
}

/// The Rewrite window of the window process, while it exists.
fn window(app: &App) -> Option<HWND> {
    let hwnd = HWND((*lock(&shared(app).hwnd))? as *mut core::ffi::c_void);
    // SAFETY: plain call; a handle of a window gone meanwhile just reports false.
    unsafe { IsWindow(Some(hwnd)) }.as_bool().then_some(hwnd)
}

/// The Rewrite window is on screen or about to be (a ready update waits until it is closed).
pub fn is_open(app: &App) -> bool {
    window(app).is_some() && lock(&shared(app).hidden_at).is_none()
}

/// A Rewrite starts: the window shows once its page has drawn the new view and reported the height ([`rewrite_resize`],
/// [`start_pump`]); created first when there is none. Nothing moves before that, so the window appears once, at its
/// place and of its size.
fn show(app: &App, rw: &Rewrite) {
    *lock(&rw.hidden_at) = None;
    *lock(&rw.pending) = Some(Instant::now());
    *lock(&rw.placed) = None;
    if window(app).is_none() {
        // the window process makes the window hidden and reports it with `rewrite_ready`
        rw.page_ready.store(false, Ordering::SeqCst);
        app.show(LABEL, None);
    }
}

/// Places the window at the selection with the height it has and shows it without activation.
fn show_now(app: &App, hwnd: HWND, rw: &Rewrite) {
    *lock(&rw.pending) = None;
    place(hwnd, rw);
    // SAFETY: plain call with a window handle; a destroyed window just fails.
    let _ = unsafe { SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW) };
    let height = *lock(&rw.height);
    log_line(app, json!({"event": "rewrite_window", "shown": true, "height": height}));
}

fn hide(app: &App, rw: &Rewrite) {
    let Some(hwnd) = window(app) else { return };
    *lock(&rw.pending) = None;
    // SAFETY: plain calls with a window handle; a destroyed window just fails.
    let had_focus = unsafe { GetForegroundWindow() } == hwnd;
    let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
    if had_focus {
        let rw = rw.clone();
        std::thread::spawn(move || { give_focus_back(&rw); });
    }
    *lock(&rw.hidden_at) = Some(Instant::now());
    log_line(app, json!({"event": "rewrite_window", "shown": false}));
}

/// Size from the page's height and the scale of the selection's monitor; place from [`rewrite_view::place`], the side
/// chosen for [`MAX_HEIGHT`] so that growing never moves the window to the other side.
fn place(hwnd: HWND, rw: &Rewrite) {
    let sel = lock(&rw.view).selection;
    let center = POINT { x: sel.x + sel.w / 2, y: sel.y + sel.h / 2 };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let (mut dpi, mut dpi_y) = (96u32, 96u32);
    // SAFETY: plain calls with local out values; the nearest monitor always exists.
    unsafe {
        let monitor = MonitorFromPoint(center, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(monitor, &mut info).as_bool() { return; }
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y).is_err() { dpi = 96; }
    }
    let scale = f64::from(dpi) / 96.0;
    let area = info.rcWork;
    let work = Rect { x: area.left, y: area.top, w: area.right - area.left, h: area.bottom - area.top };
    let client = ((WIDTH * scale).round() as i32, (*lock(&rw.height) * scale).round() as i32);
    let size = outer_size(hwnd, client);
    let reach = outer_size(hwnd, (client.0, (MAX_HEIGHT * scale).round() as i32)).1;
    let gap = (rewrite_view::GAP as f64 * scale).round() as i32;
    let (x, y) = rewrite_view::place(sel, size, reach, work, gap);
    set_bounds(hwnd, Some((x, y)), client);
    *lock(&rw.placed) = bounds(hwnd).map(|r| (r.left, r.top));
}

/// The page's height changed while the window is shown: at the selection it keeps its edge next to it (one move); moved
/// by the user it keeps its top-left corner where the user put it.
fn grow(hwnd: HWND, rw: &Rewrite) {
    let now = bounds(hwnd).map(|r| (r.left, r.top));
    let placed = *lock(&rw.placed);
    if now.is_some() && now == placed {
        place(hwnd, rw);
        return;
    }
    // SAFETY: plain call with a window handle; 0 for a destroyed window.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let scale = if dpi == 0 { 1.0 } else { f64::from(dpi) / 96.0 };
    set_bounds(hwnd, None, ((WIDTH * scale).round() as i32, (*lock(&rw.height) * scale).round() as i32));
}

fn bounds(hwnd: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    // SAFETY: plain call with a window handle and a local out value; a destroyed window just fails.
    unsafe { GetWindowRect(hwnd, &mut r) }.ok().map(|_| r)
}

/// The page reports its client height; SetWindowPos and placement use the outer size. An undecorated window with a
/// shadow still has a thin Windows border: sizing its outside to the page makes the viewport a few pixels too small.
fn outer_size(hwnd: HWND, client: (i32, i32)) -> (i32, i32) {
    let Some(outer) = bounds(hwnd) else { return client };
    let mut inner = RECT::default();
    // SAFETY: a window handle and a local out value; a destroyed window just fails.
    if unsafe { GetClientRect(hwnd, &mut inner) }.is_err() {
        return client;
    }
    (
        client.0 + (outer.right - outer.left - (inner.right - inner.left)).max(0),
        client.1 + (outer.bottom - outer.top - (inner.bottom - inner.top)).max(0),
    )
}

/// Moves (`at`, physical) and sizes the client in one call, so a shown window never shows the size at the old place or
/// the old size at the new place. A move to a monitor of another scale makes Windows (through the window's handler of
/// the scale change) resize the window to its own idea: the size is then set once more.
fn set_bounds(hwnd: HWND, at: Option<(i32, i32)>, size: (i32, i32)) {
    let (x, y) = at.unwrap_or((0, 0));
    let flags = SWP_NOZORDER | SWP_NOACTIVATE | if at.is_none() { SWP_NOMOVE } else { SET_WINDOW_POS_FLAGS(0) };
    // SAFETY: plain calls with a window handle; a destroyed window just fails.
    unsafe {
        let outer = outer_size(hwnd, size);
        let _ = SetWindowPos(hwnd, None, x, y, outer.0, outer.1, flags);
        let outer = outer_size(hwnd, size);
        if let Some(r) = bounds(hwnd)
            && (r.right - r.left, r.bottom - r.top) != outer
        {
            let _ = SetWindowPos(hwnd, None, x, y, outer.0, outer.1, flags);
        }
    }
}

/// The source comes to the front with the keyboard focus in the window that had it at `Ctrl+D`. Bringing a window
/// forward alone is not enough: an application restores the focus inside it on its own, and some put it on another
/// element first or stay there (Notepad of Windows 11 — on «File» of its menu), so the logic read
/// «the focus left the field» and closed the Rewrite. The focus is set into the remembered window through the source's
/// input queue, then the source is watched until it holds it (at least [`SETTLE_MIN`], at most [`SETTLE_MAX`]; set once
/// more if the application moved it away). Returns whether the source held it in the end.
fn give_focus_back(rw: &Rewrite) -> bool {
    let Some(top) = *lock(&rw.source) else { return false };
    let focus = *lock(&rw.source_focus);
    let top_hwnd = HWND(top as *mut core::ffi::c_void);
    // SAFETY: plain calls with window handles; a window closed meanwhile just fails.
    let held = || unsafe { GetForegroundWindow() == top_hwnd && focus.is_none_or(|f| focus_in(top) == Some(f)) };
    let set = || unsafe {
        let _ = SetForegroundWindow(top_hwnd);
        let Some(f) = focus else { return };
        let f = HWND(f as *mut core::ffi::c_void);
        if !IsWindow(Some(f)).as_bool() || !(f == top_hwnd || IsChild(top_hwnd, f).as_bool()) { return; }
        let (mine, theirs) = (GetCurrentThreadId(), GetWindowThreadProcessId(top_hwnd, None));
        let attached = theirs != 0 && theirs != mine && AttachThreadInput(mine, theirs, true).as_bool();
        let _ = SetFocus(Some(f));
        if attached { let _ = AttachThreadInput(mine, theirs, false); }
    };
    set();
    let start = Instant::now();
    let mut set_again = true;
    loop {
        std::thread::sleep(SETTLE_STEP);
        let elapsed = start.elapsed();
        let ok = held();
        if ok && elapsed >= SETTLE_MIN { return true; }
        if elapsed >= SETTLE_MAX { return ok; }
        if !ok && set_again && elapsed >= SETTLE_MIN {
            set_again = false;
            set();
        }
    }
}

/// Sends the view to the page when it changed, at most every [`EMIT_EVERY`].
pub fn start_pump(app: App) {
    let rw = shared(&app);
    std::thread::Builder::new()
        .name("rewrite-pump".into())
        .spawn(move || {
            let mut sent = 0u64;
            loop {
                std::thread::sleep(EMIT_EVERY);
                let version = rw.version.load(Ordering::SeqCst);
                if version != sent && rw.page_ready.load(Ordering::SeqCst) {
                    let view = lock(&rw.view).clone();
                    app.emit("rewrite", &view);
                    sent = version;
                }
                // The page has not reported the height of the new view in time: shown with the height it has.
                let late = lock(&rw.pending).is_some_and(|t| t.elapsed() >= SHOW_WITHOUT_HEIGHT);
                let open = lock(&rw.view).open;
                if late
                    && open
                    && rw.page_ready.load(Ordering::SeqCst)
                    && let Some(hwnd) = window(&app)
                {
                    log_line(&app, json!({"event": "rewrite_window", "height_late": true}));
                    show_now(&app, hwnd, &rw);
                }
            }
        })
        .expect("cannot start the Rewrite pump");
}

/// The window process made the Rewrite window `hwnd` and listens: it gets the view now; a Rewrite waiting for it shows
/// when the window reports the view's height. A handle that is not a window of the running window process is refused
/// and never touched: this process moves, shows and hides the window by it.
pub fn rewrite_ready(hwnd: i64, app: &App) -> Result<View, String> {
    if !window_of_process(hwnd as isize, app.ui_pid()) {
        log_line(app, json!({"event": "rewrite_window", "ready_refused": "not a window of the window process"}));
        return Err("the window is not a window of the window process".into());
    }
    let rw = shared(app);
    *lock(&rw.hwnd) = Some(hwnd as isize);
    rw.page_ready.store(true, Ordering::SeqCst);
    // The wait for the height counts from now: the window process took its start-up time before.
    let mut pending = lock(&rw.pending);
    if pending.is_some() {
        *pending = Some(Instant::now());
    }
    drop(pending);
    Ok(lock(&rw.view).clone())
}

/// `hwnd` is a window that belongs to the process `pid`.
fn window_of_process(hwnd: isize, pid: Option<u32>) -> bool {
    let Some(pid) = pid else { return false };
    let mut owner = 0u32;
    // SAFETY: plain call with a local out value; a handle that is no window gives thread 0.
    let thread = unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut core::ffi::c_void), Some(&mut owner)) };
    thread != 0 && owner == pid
}

/// The height of the page's content (logical points) after it drew the view of Rewrite `seq`: a Rewrite waiting for it
/// shows now; a shown window follows the height ([`grow`]).
pub fn rewrite_resize(height: f64, seq: u64, app: &App) {
    let rw = shared(app);
    let h = height.clamp(MIN_HEIGHT, MAX_HEIGHT);
    let changed = {
        let mut now = lock(&rw.height);
        let changed = (*now - h).abs() >= 0.5;
        *now = h;
        changed
    };
    let Some(hwnd) = window(app) else { return };
    let (open, current) = {
        let view = lock(&rw.view);
        (view.open, view.seq)
    };
    if !open || !rw.page_ready.load(Ordering::SeqCst) {
        return;
    }
    let pending = lock(&rw.pending).is_some();
    if pending {
        // A height of the previous Rewrite's view does not show the new one.
        if seq == current {
            show_now(app, hwnd, &rw);
        }
        return;
    }
    if changed && seq == current {
        grow(hwnd, &rw);
    }
}

/// A press on an empty place of the window (between the buttons, the bar of the keys): the user drags it. The window
/// process releases the mouse capture before it calls this; the window moves with the mouse without activation and
/// where it is left it stays for this Rewrite ([`grow`]).
pub fn rewrite_start_drag(app: &App) -> Result<(), String> {
    let hwnd = window(app).ok_or("no Rewrite window")?;
    // SAFETY: plain call with a window handle; the move loop runs in the window's own thread.
    unsafe { PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(SC_DRAG_MOVE), LPARAM(0)) }.map_err(|e| e.to_string())
}

/// A quick action or the own instruction (`{"kind": …, "value": …}`, [`Action`]).
pub fn rewrite_action(action: Action, expected_session_id: u64, expected_revision: u64, app: &App) -> Result<(), String> {
    choose_action(action, false, Some((expected_session_id, expected_revision)), app).map(|_| ())
}

/// The page supplies only capture identity; the selected term always comes from the native session's view.
#[derive(serde::Serialize)]
#[cfg_attr(test, derive(serde::Deserialize), serde(deny_unknown_fields))]
pub struct SpellingWord { saved: bool, language: writepilot_core::spelling::Language, guessed: bool }

pub fn rewrite_spelling_word(expected_session_id: u64, expected_revision: u64, included: Option<bool>, language: Option<writepilot_core::spelling::Language>, app: &App) -> Result<SpellingWord, String> {
    let rw = shared(app);
    let view = lock(&rw.view);
    let selection = view.spelling_selection(expected_session_id, expected_revision, language)
        .ok_or("the original one-word selection is no longer available")?;
    let shell = app.shell();
    if let Some(included) = included {
        let mut result = Ok(());
        shell.save_settings(|settings| { result = settings.spellcheck_words.set_in(selection.word, &selection.language, included); })?;
        result.map_err(str::to_string)?;
    }
    let saved = lock(&shell.settings).spellcheck_words.contains_in(selection.word, &selection.language);
    Ok(SpellingWord { saved, language: selection.language, guessed: selection.guessed })
}

#[derive(serde::Serialize)]
#[cfg_attr(test, derive(serde::Deserialize), serde(deny_unknown_fields))]
pub struct Submission {
    session_id: u64,
    revision: u64,
}

/// Edit with AI: a multiline instruction rewrites the original capture and applies the finished variant once.
pub fn rewrite_edit(instruction: String, expected_session_id: u64, expected_revision: u64, app: &App) -> Result<Submission, String> {
    choose_action(Action::Custom(instruction), true, Some((expected_session_id, expected_revision)), app)
}

fn choose_action(action: Action, auto_apply: bool, expected: Option<(u64, u64)>, app: &App) -> Result<Submission, String> {
    let rw = shared(app);
    let actions = rw.actions()?;
    let skills = crate::skills_config::load(app);
    let (submission, ownership) = {
        let mut view = lock(&rw.view);
        if expected.is_some_and(|(session, revision)| !view.matches_operation(session, revision)) {
            return Err("the Rewrite selection or action changed; submit the instruction again".into());
        }
        let revision = writepilot_runtime::next_rewrite_revision();
        if !view.choose(action.clone()) {
            return Err("no Rewrite is open or the instruction is empty or too long".into());
        }
        rw.revoke();
        let ownership = RewriteOwnership { session_id: view.session_id, revision, active: Arc::new(AtomicBool::new(true)) };
        *lock(&rw.ownership) = Some(ownership.clone());
        view.revision = revision;
        (Submission { session_id: view.session_id, revision }, ownership)
    };
    rw.changed();
    actions.action(action, skills, auto_apply, ownership);
    Ok(submission)
}

/// The button «Replace»; `Enter` reaches the loop through its keyboard hook.
pub fn rewrite_accept(expected_session_id: u64, expected_revision: u64, app: &App) -> Result<(), String> {
    let rw = shared(app);
    let actions = rw.actions()?;
    let view = lock(&rw.view);
    if !view.matches_operation(expected_session_id, expected_revision) || !view.can_accept() {
        return Err("the variant is not complete".into());
    }
    actions.accept(expected_session_id, expected_revision);
    Ok(())
}

/// The button «Close» or `Esc` while the window has the focus. The loop releases the source before hiding.
pub fn rewrite_cancel(expected_session_id: u64, expected_revision: u64, app: &App) -> Result<(), String> {
    let rw = shared(app);
    if !lock(&rw.view).matches_operation(expected_session_id, expected_revision) {
        return Err("the Rewrite selection or action changed".into());
    }
    cancel_open_view(app, &rw, expected_session_id);
    Ok(())
}

/// A click in the field of the own instruction: the window process has made its window focusable and taken the focus
/// (the click is the user's input to it, so Windows lets it take the foreground); the loop hears that the keys are the
/// window's now.
pub fn rewrite_take_focus(expected_session_id: u64, expected_revision: u64, app: &App) -> Result<(), String> {
    let rw = shared(app);
    let view = lock(&rw.view);
    if !view.matches_operation(expected_session_id, expected_revision) { return Err("the Rewrite selection or action changed".into()); }
    let hwnd = window(app).ok_or("no Rewrite window")?;
    drop(view);
    bring_forward(app, hwnd);
    if let Ok(actions) = shared(app).actions() {
        actions.focus(expected_session_id, true);
    }
    log_line(app, json!({"event": "rewrite_window", "focus": "taken"}));
    Ok(())
}

/// `Tab` resting on Edit with AI or the instruction field: Windows refuses the foreground to both processes:
/// a key the keyboard hook swallowed is no input to either, so the window process's own call,
/// the right lent with the key (`AllowSetForegroundWindow`: error 5) and the plain call here (input queues attached) all
/// fail. A lone `Alt` sent here lets the next call through, as the earlier web-view build did through its window
/// library (tao `force_window_active`). After a click the window is in front already: nothing to do. Every attempt
/// goes to `app.log` (`rewrite_focus`).
fn bring_forward(app: &App, hwnd: HWND) {
    // SAFETY: plain calls with window handles and local values; a refusal leaves the focus in the application (the
    // window process checks after 250 ms).
    unsafe {
        let front = GetForegroundWindow();
        if front == hwnd { return; }
        let before = front_pid();
        let (mine, theirs) = (GetCurrentThreadId(), GetWindowThreadProcessId(front, None));
        let gui = IsGUIThread(false).as_bool();
        SetLastError(WIN32_ERROR(0));
        let attached = theirs != 0 && theirs != mine && AttachThreadInput(mine, theirs, true).as_bool();
        let attach_err = GetLastError().0;
        SetLastError(WIN32_ERROR(0));
        let plain = SetForegroundWindow(hwnd).as_bool();
        let plain_err = GetLastError().0;
        if attached { let _ = AttachThreadInput(mine, theirs, false); }
        let mut line = json!({"event": "rewrite_focus", "step": "bring_forward", "thread": mine, "gui_thread": gui,
            "lock_timeout_ms": lock_timeout(), "front_pid_before": before, "attached": attached, "attach_error": attach_err,
            "plain": plain, "plain_error": plain_err, "front_pid_plain": front_pid()});
        if GetForegroundWindow() != hwnd {
            let sent = send_alt();
            SetLastError(WIN32_ERROR(0));
            let again = SetForegroundWindow(hwnd).as_bool();
            line["alt_sent"] = json!(sent);
            line["after_alt"] = json!(again);
            line["after_alt_error"] = json!(GetLastError().0);
        }
        line["in_front"] = json!(GetForegroundWindow() == hwnd);
        line["front_pid_after"] = json!(front_pid());
        log_line(app, line);
    }
}

/// A lone `Alt` press and release, as tao's `force_window_active` sends it; returns how many of the two went in.
fn send_alt() -> u32 {
    // SAFETY: plain calls with local input records.
    unsafe {
        let scan = MapVirtualKeyW(u32::from(VK_MENU.0), MAPVK_VK_TO_VSC) as u16;
        let key = |up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_LMENU, wScan: scan,
                dwFlags: if up { KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP } else { KEYEVENTF_EXTENDEDKEY }, time: 0, dwExtraInfo: 0 } },
        };
        SendInput(&[key(false), key(true)], size_of::<INPUT>() as i32)
    }
}

/// The process of the window in front, for `app.log`.
fn front_pid() -> u32 {
    let mut pid = 0u32;
    // SAFETY: plain calls; the pid out pointer is a local.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)); }
    pid
}

/// `ForegroundLockTimeout` of the user (ms), for `app.log`.
fn lock_timeout() -> u32 {
    let mut ms = 0u32;
    // SAFETY: the out value is a local u32, as SPI_GETFOREGROUNDLOCKTIMEOUT wants.
    let _ = unsafe {
        SystemParametersInfoW(SPI_GETFOREGROUNDLOCKTIMEOUT, 0, Some(&mut ms as *mut u32 as *mut core::ffi::c_void), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))
    };
    ms
}

/// The instruction was sent or left (`to_source`: the focus goes back to the application with the text), or the user
/// went to another window (`to_source` false): the window shows on without taking the focus, the variant stays and
/// `Enter` in the application still accepts it. Only `Esc`, «Close» and Alt+F4 cancel.
/// Answers once the focus is back (the window then sends the instruction or replaces); each pipe call has its own thread.
/// The window process makes its window unfocusable again and allows this process to the foreground before the call.
pub fn rewrite_return_focus(to_source: bool, expected_session_id: u64, expected_revision: u64, app: &App) -> Result<(), String> {
    let rw = shared(app);
    // the guard ends with the block: nothing held over the wait below
    if !lock(&rw.view).matches_operation(expected_session_id, expected_revision) {
        return Err("the Rewrite selection or action changed; focus was not moved".into());
    }
    if !to_source {
        // the user went to another window; while the focus is on its way back to the source, the return tells the loop
        if !rw.returning.load(Ordering::SeqCst) && let Ok(actions) = rw.actions() {
            actions.focus(expected_session_id, false);
        }
        return Ok(());
    }
    // The loop hears that the window's field lost the focus only when the source holds it again: until then a reading
    // of the source on its way back (another element of it for a moment) is not «the focus left the field».
    rw.returning.store(true, Ordering::SeqCst);
    let held = give_focus_back(&rw);
    rw.returning.store(false, Ordering::SeqCst);
    if let Ok(actions) = rw.actions() {
        actions.focus(expected_session_id, false);
    }
    log_line(app, json!({"event": "rewrite_window", "focus": "returned", "held": held}));
    Ok(())
}

/// The button «Copy»: the variant into the clipboard of Windows.
pub fn rewrite_copy(expected_session_id: u64, expected_revision: u64, app: &App) -> Result<(), String> {
    let rw = shared(app);
    let view = lock(&rw.view);
    if !view.matches_operation(expected_session_id, expected_revision) { return Err("the Rewrite selection or action changed".into()); }
    let text = view.text.clone();
    if text.trim().is_empty() {
        return Err("nothing to copy".into());
    }
    writepilot_replace::copy_text(&text).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::GetDesktopWindow;

    #[test]
    fn a_window_is_accepted_only_from_its_own_process() {
        // SAFETY: plain calls; the desktop window always exists and belongs to another process.
        let desktop = unsafe { GetDesktopWindow() };
        let mut owner = 0u32;
        unsafe { GetWindowThreadProcessId(desktop, Some(&mut owner)) };
        let desktop = desktop.0 as isize;
        assert!(owner != 0 && owner != std::process::id());
        assert!(window_of_process(desktop, Some(owner)));
        assert!(!window_of_process(desktop, Some(std::process::id())));
        assert!(!window_of_process(desktop, None));
        assert!(!window_of_process(0, Some(owner)));
    }
}
