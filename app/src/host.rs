//! The main process without the web host: the data folders, one instance, the hidden host window with the
//! message loop of the main thread, the tray icon and its menu, and the window process reached through the pipe.
//!
//! - Paths are those the former host gave for `identifier = app.writepilot`: `%APPDATA%\app.writepilot` (`app_data_dir`: the
//!   settings and the store) and `%LOCALAPPDATA%\app.writepilot` (`app_local_data_dir`: logs and models), both taken
//!   from the known folders as the former host did.
//! - One instance: the mutex `Local\WritePilot.Main`; the first instance owns the message-only window of class
//!   `WritePilotHost`, a second start sends it `WM_COPYDATA` "open" and ends.
//! - The tray icon and its menu (`tray-icon`, `muda`) live on the main thread: other threads hand their changes over
//!   with [`App::tray`] / [`App::on_tray`], which post a message to the host window.
use std::cell::RefCell;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread::ThreadId;
use std::time::Duration;

use serde::Serialize;
use tray_icon::menu::{Menu, MenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_RoamingAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowExW, GetMessageW, GetSystemMetrics, GetWindowThreadProcessId,
    HWND_MESSAGE, MSG, SM_CXSMICON,
    PostMessageW, PostQuitMessage, RegisterClassW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, TranslateMessage, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_APP, WM_COPYDATA, WNDCLASSW,
};
use windows::core::{GUID, w};

use crate::ipc;
use crate::ui_process::UiProcess;
use crate::{Shell, write_log};

/// The application identifier: the name of both data folders.
pub const IDENTIFIER: &str = "app.writepilot";
/// `WM_COPYDATA` tag of the request of a second instance; the data is [`OPEN`].
const COPYDATA_OPEN: usize = 0x5750_4f50;
const OPEN: &[u8] = b"open";
/// Tray jobs wait in [`HostInner::jobs`].
const WM_TRAY_JOBS: u32 = WM_APP + 1;
/// End the message loop; `wParam` is the exit code.
const WM_EXIT: u32 = WM_APP + 2;

type TrayJob = Box<dyn FnOnce(&mut Tray) + Send>;

pub struct HostInner {
    /// The folder of `writepilot.exe`.
    pub install: PathBuf,
    /// `%APPDATA%\app.writepilot`.
    pub data: PathBuf,
    /// `%LOCALAPPDATA%\app.writepilot`.
    pub local: PathBuf,
    shared: OnceLock<Shell>,
    server: OnceLock<ipc::Server>,
    ui: OnceLock<UiProcess>,
    window: AtomicIsize,
    main_thread: ThreadId,
    jobs: Mutex<Vec<TrayJob>>,
}

/// The handle every part of the main process shares (it took the place of the former host's application handle).
#[derive(Clone)]
pub struct App(Arc<HostInner>);

impl Deref for App {
    type Target = HostInner;
    fn deref(&self) -> &HostInner {
        &self.0
    }
}

static APP: OnceLock<App> = OnceLock::new();

thread_local! {
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
}

impl App {
    /// Made on the main thread, once.
    pub fn new(install: PathBuf, data: PathBuf, local: PathBuf) -> App {
        let app = App(Arc::new(HostInner {
            install,
            data,
            local,
            shared: OnceLock::new(),
            server: OnceLock::new(),
            ui: OnceLock::new(),
            window: AtomicIsize::new(0),
            main_thread: std::thread::current().id(),
            jobs: Mutex::new(Vec::new()),
        }));
        let _ = APP.set(app.clone());
        app
    }

    pub fn set_shared(&self, shared: Shell) {
        let _ = self.shared.set(shared);
    }

    /// `None` only before the start has built it.
    pub fn shared(&self) -> Option<Shell> {
        self.shared.get().cloned()
    }

    /// The shared state; the start builds it before any command, pump or event of the loop can reach this.
    pub fn shell(&self) -> Shell {
        self.shared().expect("the shared state is built at start")
    }

    /// Starts the pipe server and its window process. An occupied name leaves the windows closed (`ui_pipe_busy`); the
    /// suggestions work on.
    pub fn start_pipe(&self, handler: ipc::Handler) {
        let local = self.local.clone();
        let log: ipc::Log = Arc::new(move |mut line| write_log(&local, &mut line));
        let name = ipc::pipe_name();
        match ipc::Server::start(&name, None, handler, log.clone()) {
            Ok(server) => {
                // the server and this handle live as long as the process: the cycle is never meant to be freed
                let app = self.clone();
                server.on_gone(Arc::new(move || crate::rewrite_window::ui_gone(&app)));
                let _ = self.ui.set(UiProcess::new(&self.install, &name, server.clone(), log));
                let _ = self.server.set(server);
            }
            Err(e) => write_log(&self.local, &mut serde_json::json!({"event": "ui_pipe_busy", "error": e.to_string()})),
        }
    }

    /// An event to the window process (when it is connected).
    pub fn emit(&self, name: &str, payload: impl Serialize) {
        if let (Some(server), Ok(value)) = (self.server.get(), serde_json::to_value(payload)) {
            server.emit(name, value);
        }
    }

    /// Opens a window of the window process (`main` with a wizard step or settings section, or `rewrite`), starting
    /// the process first. The main window may come to the front: this process has the user's input (tray, field icon);
    /// the Rewrite window never takes the focus by showing.
    pub fn show(&self, window: &str, step: Option<&str>) {
        let (Some(server), Some(ui)) = (self.server.get(), self.ui.get()) else { return };
        let Ok(pid) = ui.ensure_running() else { return };
        if window == "main" {
            // SAFETY: plain call; a refusal only means the window opens behind the others.
            let _ = unsafe { AllowSetForegroundWindow(pid) };
        }
        server.show(window, step);
    }

    /// Starts the window process ahead of the first window and keeps it for the life of this process:
    /// a cold start of it took 49-65 s to the first window in a test run, a warm one about 10 s. It does not end by
    /// idleness; when it ends (a crash) the next window starts it again ([`App::show`]).
    pub fn warm_ui(&self) {
        if let Some(ui) = self.ui.get() {
            let _ = ui.ensure_running();
        }
    }

    /// The PID of the window process while it runs.
    pub fn ui_pid(&self) -> Option<u32> {
        self.ui.get().and_then(UiProcess::pid)
    }

    /// The window process is to quit (before the exit and before the restart on an update). One that does not exit
    /// within [`crate::ui_process::QUIT_GRACE`], or got no `quit` (still starting), is terminated: the update
    /// helper waits for the install folder to be free.
    pub fn quit_ui(&self) {
        let delivered = self.server.get().is_some_and(ipc::Server::quit);
        if let Some(ui) = self.ui.get() {
            ui.stop(if delivered { crate::ui_process::QUIT_GRACE } else { std::time::Duration::ZERO });
        }
    }

    /// Ends the message loop with `code`; the exit itself runs on the main thread ([`run`]).
    pub fn exit(&self, code: i32) {
        let hwnd = self.window.load(Ordering::SeqCst);
        // SAFETY: the host window lives until the end of the process.
        let posted = hwnd != 0 && unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_EXIT, WPARAM(code as u32 as usize), LPARAM(0)) }.is_ok();
        if !posted {
            std::process::exit(code);
        }
    }

    /// A change of the tray from any thread; it runs on the main thread.
    pub fn tray(&self, job: impl FnOnce(&mut Tray) + Send + 'static) {
        if std::thread::current().id() == self.main_thread {
            run_tray_job(Box::new(job));
            return;
        }
        crate::lock(&self.jobs).push(Box::new(job));
        let hwnd = self.window.load(Ordering::SeqCst);
        if hwnd != 0 {
            // SAFETY: the host window lives until the end of the process.
            let _ = unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_TRAY_JOBS, WPARAM(0), LPARAM(0)) };
        }
    }

    /// A change of the tray whose result the caller needs; `None` when the main thread did not answer in time or
    /// there is no tray.
    pub fn on_tray<R: Send + 'static>(&self, job: impl FnOnce(&mut Tray) -> R + Send + 'static) -> Option<R> {
        let (tx, rx) = mpsc::channel();
        self.tray(move |t| {
            let _ = tx.send(job(t));
        });
        rx.recv_timeout(Duration::from_secs(5)).ok()
    }
}

fn run_tray_job(job: TrayJob) {
    TRAY.with(|t| {
        if let Some(tray) = t.borrow_mut().as_mut() {
            job(tray);
        }
    });
}

/// `%APPDATA%\app.writepilot` and `%LOCALAPPDATA%\app.writepilot` (the former host's `app_data_dir`, `app_local_data_dir`).
pub fn data_dirs() -> Option<(PathBuf, PathBuf)> {
    Some((known_folder(&FOLDERID_RoamingAppData)?.join(IDENTIFIER), known_folder(&FOLDERID_LocalAppData)?.join(IDENTIFIER)))
}

fn known_folder(id: &GUID) -> Option<PathBuf> {
    // SAFETY: the returned string is freed with CoTaskMemFree once copied.
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let path = p.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(p.0 as _));
        path
    }
}

/// `false`: another instance runs; it was asked to open its window and this start ends.
pub fn single_instance() -> bool {
    // SAFETY: the mutex handle is kept for the life of the process (never closed).
    let first = match unsafe { CreateMutexW(None, false, w!("Local\\WritePilot.Main")) } {
        Ok(_) => (unsafe { GetLastError() }) != ERROR_ALREADY_EXISTS,
        Err(_) => true,
    };
    if first {
        return true;
    }
    // The first instance may still be starting: its window comes a moment after its mutex.
    for _ in 0..40 {
        // SAFETY: plain calls; the data outlives the synchronous send.
        unsafe {
            if let Ok(hwnd) = FindWindowExW(Some(HWND_MESSAGE), None, w!("WritePilotHost"), None) {
                // This start came from the user (a shortcut, Explorer) and may bring a window to the front; the right is
                // handed to the first instance, which hands it on to the window process (`App::show`). Without it the
                // settings window stays behind the window the user started this from.
                let mut pid = 0u32;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid != 0 {
                    let _ = AllowSetForegroundWindow(pid);
                }
                let data = COPYDATASTRUCT { dwData: COPYDATA_OPEN, cbData: OPEN.len() as u32, lpData: OPEN.as_ptr() as _ };
                let _ = SendMessageTimeoutW(hwnd, WM_COPYDATA, WPARAM(0), LPARAM(&data as *const _ as isize), SMTO_ABORTIFHUNG, 5000, None);
                return false;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// The message-only host window; a second instance finds it by its class.
pub fn create_window(app: &App) -> windows::core::Result<()> {
    // SAFETY: a window class with a static name and procedure, a message-only window of this thread.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW { lpfnWndProc: Some(host_proc), hInstance: instance.into(), lpszClassName: w!("WritePilotHost"), ..Default::default() };
        RegisterClassW(&class);
        let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), w!("WritePilotHost"), w!("WritePilot"), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(instance.into()), None)?;
        app.window.store(hwnd.0 as isize, Ordering::SeqCst);
    }
    Ok(())
}

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COPYDATA => {
            // SAFETY: Windows hands a valid COPYDATASTRUCT for the duration of the message.
            let data = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
            let bytes = if data.lpData.is_null() { &[][..] } else { unsafe { std::slice::from_raw_parts(data.lpData as *const u8, data.cbData as usize) } };
            if data.dwData == COPYDATA_OPEN && bytes == OPEN && let Some(app) = APP.get() {
                crate::open_window(app);
            }
            LRESULT(1)
        }
        WM_TRAY_JOBS => {
            if let Some(app) = APP.get() {
                let jobs = std::mem::take(&mut *crate::lock(&app.jobs));
                jobs.into_iter().for_each(run_tray_job);
            }
            LRESULT(0)
        }
        WM_EXIT => {
            // SAFETY: plain call on the thread of the loop.
            unsafe { PostQuitMessage(wparam.0 as i32) };
            LRESULT(0)
        }
        // SAFETY: the default procedure for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// The message loop of the main thread until [`App::exit`]; returns the exit code.
pub fn run() -> i32 {
    let mut msg = MSG::default();
    // SAFETY: the standard loop of this thread's messages.
    unsafe {
        loop {
            let r = GetMessageW(&mut msg, None, 0, 0);
            if r.0 == 0 {
                return msg.wParam.0 as i32;
            }
            if r.0 == -1 {
                return 3;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// The tray icon, its menu and the application's own icon (main thread only).
pub struct Tray {
    pub icon: TrayIcon,
    pub status: MenuItem,
    menu: Menu,
    apply_update: MenuItem,
    update_shown: bool,
    /// The application's icon as RGBA: the image of `icons/icon.ico` drawn for the notification area's icon size.
    default: Option<(Vec<u8>, u32, u32)>,
}

impl Tray {
    /// The menu «status · Open WritePilot… · Quit», shown on the left click too; «Update now» comes in
    /// when an update is ready.
    pub fn install(lang: writepilot_core::settings::Language, status_line: &str, tooltip: &str, visible: bool) -> Result<bool, String> {
        use writepilot_core::settings::Language;
        let (open, quit) = match lang {
            Language::Ru => ("Открыть WritePilot…", "Выход"),
            Language::Zh => ("打开 WritePilot…", "退出"),
            _ => ("Open WritePilot…", "Quit"),
        };
        let status = MenuItem::with_id("status", status_line, false, None);
        let open = MenuItem::with_id("open", open, true, None);
        let quit = MenuItem::with_id("quit", quit, true, None);
        let menu = Menu::with_items(&[&status, &open, &quit]).map_err(|e| e.to_string())?;
        let apply_update = MenuItem::with_id("apply_update", "", true, None);
        // The notification area draws small icons (SM_CXSMICON: 16 px at 100 %, 20 at 125 %…, the process is per-monitor
        // aware); the frame drawn for that size stays sharp, the 256-px one shrunk by the shell did not.
        let side = unsafe { GetSystemMetrics(SM_CXSMICON) };
        let default = app_icon_rgba(side.clamp(16, 256) as u32);
        let mut builder = TrayIconBuilder::new()
            .with_id(crate::system_integration::TRAY_ID)
            .with_tooltip(tooltip)
            .with_menu(Box::new(menu.clone()))
            // The menu opens on the left click too, also from the hidden part of the notification area.
            .with_menu_on_left_click(true);
        if let Some(icon) = default.as_ref().and_then(|(rgba, w, h)| Icon::from_rgba(rgba.clone(), *w, *h).ok()) {
            builder = builder.with_icon(icon);
        }
        let icon = builder.build().map_err(|e| e.to_string())?;
        icon.set_visible(visible).map_err(|e| e.to_string())?;
        // Whether the notification area took the icon (`Shell_NotifyIconGetRect`); `false` with `visible` is a missing icon.
        let registered = icon.rect().is_some();
        TRAY.with(|t| *t.borrow_mut() = Some(Tray { icon, status, menu, apply_update, update_shown: false, default }));
        Ok(registered)
    }

    /// The icon when no download runs: the application's own, with the mark of screen recognition while it runs.
    pub fn plain_icon(&self, recognizing: bool) -> Option<Icon> {
        let (rgba, w, h) = self.default.as_ref()?;
        let pixels = if recognizing { crate::tray::recognizing_mark(rgba, *w, *h) } else { rgba.clone() };
        Icon::from_rgba(pixels, *w, *h).ok()
    }

    /// «Update now» with its text, put into the menu once.
    pub fn show_update(&mut self, text: &str) {
        self.apply_update.set_text(text);
        if !self.update_shown && self.menu.insert(&self.apply_update, 1).is_ok() {
            self.update_shown = true;
        }
    }
}

/// The smallest image of `icons/icon.ico` at least `side` px wide (the largest when none is).
fn app_icon_rgba(side: u32) -> Option<(Vec<u8>, u32, u32)> {
    let dir = ico::IconDir::read(std::io::Cursor::new(include_bytes!("../icons/icon.ico"))).ok()?;
    let key = |e: &&ico::IconDirEntry| (e.width() < side, if e.width() < side { u32::MAX - e.width() } else { e.width() }, u16::MAX - e.bits_per_pixel());
    let entry = dir.entries().iter().min_by_key(key)?;
    let image = entry.decode().ok()?;
    Some((image.rgba_data().to_vec(), image.width(), image.height()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_occupied_pipe_name_leaves_the_windows_closed_and_the_process_running() {
        let dir = std::env::temp_dir().join(format!("wp-host-{}", std::process::id()));
        let handler: ipc::Handler = Arc::new(|_, _| Ok(serde_json::Value::Null));
        let quiet: ipc::Log = Arc::new(|_| {});
        let _other = ipc::Server::start(&ipc::pipe_name(), None, handler.clone(), quiet).expect("the first server");
        let app = App::new(dir.clone(), dir.join("data"), dir.join("local"));
        app.start_pipe(handler);
        assert!(app.server.get().is_none());
        app.show("main", None);
        assert_eq!(app.ui_pid(), None, "nothing is started without the pipe");
        let log = std::fs::read_to_string(dir.join("local").join("logs").join("app.log")).expect("app.log");
        assert!(log.contains("\"ui_pipe_busy\""), "{log}");
    }

    #[test]
    fn the_tray_takes_the_icon_frame_drawn_for_its_size() {
        for (side, want) in [(16, 16), (20, 20), (24, 24), (30, 32), (36, 40), (256, 256), (300, 256)] {
            let (rgba, w, h) = app_icon_rgba(side).expect("icons/icon.ico decodes");
            assert_eq!((w, h), (want, want), "side {side}");
            assert_eq!(rgba.len(), (w * h * 4) as usize);
        }
    }
}
