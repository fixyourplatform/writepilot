//! Update of the program: the processes around `writepilot_core::update`.
//!
//! - A release build (version and build time built in by the release build) replaces itself, portable (`portable.txt`
//!   next to the exe) or installed alike. A portable folder updates by the ZIP; an installed one by the installer of
//!   the manifest, which after its checks unpacks itself into `.update\new\` (`/S /STAGE`) and changes nothing else:
//!   from there both go the same way.
//! - Checks: [`CHECK_AFTER_START`] after the start and every [`CHECK_EVERY`], whatever «Update automatically» says;
//!   the button «Check now» at any time. Timer and button go through one thread, so one operation runs at a time.
//! - A newer signed manifest: the ZIP (installer) is downloaded into `.update\<version>.zip` (`<version>-setup.exe`),
//!   resumable, checked, unpacked into `.update\new\` and the journal is prepared; the lock `.update\lock` is held from
//!   then on.
//! - Applied, while «Update automatically» is on, when the user has not touched the keyboard or the mouse for
//!   [`update::IDLE_BEFORE_APPLY`] and the Rewrite window is closed (`update::timer_step`); at any time by «Update
//!   now» (tray item, the Updates card, the Home row): a copy of the new exe in `%TEMP%` runs with
//!   `--apply-update <folder> <pid>` ([`helper_main`]), this process quits as by «Quit».
//! - The helper waits for the process and its engine to end, replaces the files by the journal, starts the new
//!   program and waits [`READY_WAIT`] for its `.update\ready` (written at [`mark_ready`]); without it the old version
//!   comes back and starts.
//! - A start finds an unfinished journal and settles it before anything else ([`at_start`]).
//!
//! The log (`app.log`) gets checks, downloads, applications and roll-backs, never text of the user.

use std::fs::File;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use crate::host::App;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, OpenProcess, TerminateProcess, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, STARTF_FORCEOFFFEEDBACK,
    STARTUPINFOW, STARTUPINFOW_FLAGS, WaitForSingleObject,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use writepilot_core::download::{self, HttpTransport, Target};
use writepilot_core::settings::Language;
use writepilot_core::update::{
    self, Build, CHECK_AFTER_START, CHECK_EVERY, EXE, HELPER_PREFIX, INSTALLER_URL, Journal, NoFaults,
    Paths, Phase, READY_WAIT, Recovery,
};

use crate::{lock, write_log};

/// The version and build time the release build sets; `None` in development builds.
pub fn build() -> Option<Build> {
    Build::from_env(option_env!("WRITEPILOT_VERSION"), option_env!("WRITEPILOT_BUILD_TIME"))
}

/// What the settings show under «Update automatically».
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    Idle,
    Checking,
    UpToDate,
    Downloading { percent: u8 },
    /// Downloaded and checked; restarts when the user is not typing.
    Ready { version: String },
    Applying { version: String },
    Error { message: String },
}

#[derive(Clone, serde::Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub struct UpdateView {
    /// `portable`: updates by the ZIP; `installed`: updates by the installer; `off`: a development build.
    #[cfg_attr(test, serde(deserialize_with = "crate::leak::str"))]
    mode: crate::Fixed,
    version: Option<String>,
    /// Latest version from a manifest whose signature was verified, including while downloading.
    latest_version: Option<String>,
    status: Status,
}

/// The folder of a downloaded update ready to apply.
struct Prepared {
    version: String,
    /// `.update\lock`, held until the helper takes over.
    lock: File,
}

pub struct Updater {
    paths: Paths,
    local: PathBuf,
    build: Option<Build>,
    portable: bool,
    status: Mutex<Status>,
    latest_version: Mutex<Option<String>>,
    /// «Check now» was pressed and not yet served.
    asked: Mutex<bool>,
    wake: Condvar,
    prepared: Mutex<Option<Prepared>>,
    applying: AtomicBool,
}

impl Updater {
    pub fn new(install: &Path, local: &Path) -> Arc<Updater> {
        let paths = Paths::new(install);
        Arc::new(Updater {
            portable: paths.is_portable(),
            paths,
            local: local.to_path_buf(),
            build: build(),
            status: Mutex::new(Status::Idle),
            latest_version: Mutex::new(None),
            asked: Mutex::new(false),
            wake: Condvar::new(),
            prepared: Mutex::new(None),
            applying: AtomicBool::new(false),
        })
    }

    /// Updates itself: a release build, portable or installed.
    pub fn enabled(&self) -> bool {
        self.build.is_some()
    }

    /// For the log line `start`.
    pub fn portable(&self) -> bool {
        self.portable
    }

    pub fn view(&self) -> UpdateView {
        let mode = match (&self.build, self.portable) {
            (None, _) => "off",
            (Some(_), true) => "portable",
            (Some(_), false) => "installed",
        };
        UpdateView { mode, version: self.build.as_ref().map(|b| b.version.clone()), latest_version: lock(&self.latest_version).clone(), status: lock(&self.status).clone() }
    }

    fn log(&self, mut line: serde_json::Value) {
        write_log(&self.local, &mut line);
    }

    fn set(&self, app: &App, status: Status) {
        let changed = {
            let mut s = lock(&self.status);
            let changed = *s != status;
            *s = status;
            changed
        };
        if changed {
            app.emit("update", self.view());
        }
    }

    /// «Check now».
    pub fn ask(&self) {
        *lock(&self.asked) = true;
        self.wake.notify_all();
    }

    /// «Update now» in the tray menu (one button, the version stays in the card, not in the name).
    fn show_tray_item(&self, app: &App, lang: Language) {
        let text = match lang {
            Language::Ru => "Обновить сейчас",
            Language::Zh => "立即更新",
            _ => "Update now",
        };
        app.tray(move |t| t.show_update(text));
    }
}

fn auto_on(app: &App) -> bool {
    app.shared().is_some_and(|s| lock(&s.settings).auto_update.0)
}

/// Release builds check and apply; development builds do nothing.
pub fn start(app: App, up: Arc<Updater>) {
    if up.build.is_none() {
        return;
    }
    let (a, u) = (app.clone(), up.clone());
    std::thread::Builder::new()
        .name("update-check".into())
        .spawn(move || {
            let mut next = Instant::now() + CHECK_AFTER_START;
            loop {
                let manual = {
                    let mut asked = lock(&u.asked);
                    loop {
                        if *asked {
                            break true;
                        }
                        let now = Instant::now();
                        if update::timer_step(auto_on(&a), now >= next, false, Duration::ZERO).check {
                            break false;
                        }
                        let wait = next.saturating_duration_since(now).max(Duration::from_secs(1));
                        asked = u.wake.wait_timeout(asked, wait).unwrap_or_else(|e| e.into_inner()).0;
                    }
                };
                *lock(&u.asked) = false;
                if !manual {
                    next = Instant::now() + CHECK_EVERY;
                }
                if u.applying.load(Ordering::SeqCst) {
                    continue;
                }
                check(&a, &u, manual);
            }
        })
        .expect("cannot start the update thread");
    std::thread::Builder::new()
        .name("update-apply".into())
        .spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(5));
                let ready = lock(&up.prepared).is_some();
                if update::timer_step(auto_on(&app), false, ready, idle_for()).install && !crate::rewrite_window::is_open(&app) {
                    apply(&app, &up, "idle");
                }
            }
        })
        .expect("cannot start the update thread");
}

/// Time since the last keyboard or mouse input of the session.
fn idle_for() -> Duration {
    let mut info = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    if !unsafe { GetLastInputInfo(&mut info) }.as_bool() {
        return Duration::ZERO;
    }
    Duration::from_millis(u64::from(unsafe { GetTickCount() }.wrapping_sub(info.dwTime)))
}

fn check(app: &App, up: &Updater, manual: bool) {
    if let Some(p) = lock(&up.prepared).as_ref() {
        up.set(app, Status::Ready { version: p.version.clone() });
        return;
    }
    up.set(app, Status::Checking);
    up.log(json!({"event": "update_check", "manual": manual}));
    match fetch_and_prepare(app, up) {
        Ok(None) => {
            up.log(json!({"event": "update_check", "result": "up_to_date"}));
            up.set(app, Status::UpToDate);
        }
        Ok(Some(version)) => {
            up.log(json!({"event": "update_ready", "version": version}));
            up.show_tray_item(app, app.shared().map_or(Language::En, |s| s.lang_now()));
            up.set(app, Status::Ready { version });
        }
        Err(message) => {
            up.log(json!({"event": "update_error", "error": message}));
            up.set(app, Status::Error { message });
        }
    }
}

/// Checks the signed manifest; a newer release is downloaded, checked and unpacked into `.update\new\`: `Some(version)`
/// ready to apply.
fn fetch_and_prepare(app: &App, up: &Updater) -> Result<Option<String>, String> {
    let own = up.build.as_ref().ok_or("not a release build")?;
    let transport = HttpTransport::with_user_agent(&format!("WritePilot/{}", own.version));
    let checked = match update::check_release(&transport, own, update::update_key()) {
        Ok(checked) => checked,
        Err(e) => {
            up.log(json!({"event": "update_manifest_check_failed", "reason": e.to_string()}));
            return Err(e.to_string());
        }
    };
    let manifest = checked.manifest;
    *lock(&up.latest_version) = Some(manifest.version.clone());
    if !checked.newer {
        return Ok(None);
    }
    let package = manifest.package_for(up.portable).map_err(|e| e.to_string())?.clone();
    let held = update::try_lock(&up.paths).map_err(|e| e.to_string())?.ok_or("another update of this folder is running")?;
    if Journal::load(&up.paths).map_err(|e| e.to_string())?.is_some() {
        return Err("an earlier update is not settled yet; it is settled at the next start".into());
    }
    // Anything an earlier attempt left, except the download of this version (it resumes).
    let zip = if up.portable { up.paths.zip(&manifest.version) } else { up.paths.setup(&manifest.version) };
    let keep = |p: &Path| p == up.paths.lock() || p.to_string_lossy().starts_with(&*zip.to_string_lossy());
    if let Ok(entries) = std::fs::read_dir(up.paths.update_dir()) {
        for e in entries.flatten() {
            let p = e.path();
            if !keep(&p) {
                let _ = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
            }
        }
    }
    up.log(json!({"event": "update_download", "version": manifest.version, "size": package.size}));
    let target = Target { url: &package.url, path: &zip, size: package.size, sha256: &package.sha256 };
    let cancel = AtomicBool::new(false);
    let mut shown = None;
    let mut progress = |got: u64, total: u64| {
        let percent = if total == 0 { 0 } else { (got.saturating_mul(100) / total).min(100) as u8 };
        if shown != Some(percent) {
            shown = Some(percent);
            up.set(app, Status::Downloading { percent });
        }
    };
    // A broken connection resumes: three more attempts after a pause.
    let mut attempts = 0;
    loop {
        match download::download(&transport, &target, &cancel, &mut progress) {
            Err(e) if attempts < 3 && writepilot_core::fetch::is_retryable(&e) => {
                attempts += 1;
                std::thread::sleep(Duration::from_secs(5));
            }
            Err(e) => return Err(e.to_string()),
            Ok(_) => break,
        }
    }
    if let Err(e) = update::check_package(&zip, &package, &manifest.version, update::update_key()) {
        let _ = std::fs::remove_file(&zip);
        up.log(json!({"event": "update_package_rejected", "version": manifest.version, "reason": e.to_string()}));
        return Err(e.to_string());
    }
    if up.portable {
        update::unpack(&zip, &up.paths, &package.sha256).map_err(|e| e.to_string())?;
    } else {
        stage_installer(&zip)?;
        update::staged(&up.paths).map_err(|e| e.to_string())?;
    }
    update::prepare(&up.paths, &manifest.version).map_err(|e| e.to_string())?;
    *lock(&up.prepared) = Some(Prepared { version: manifest.version.clone(), lock: held });
    Ok(Some(manifest.version))
}

/// The checked installer unpacks the new version next to itself, into `.update\new\` (`/S /STAGE`,
/// `app/installer/writepilot.nsi`): no process ends, no registry key or shortcut changes. Started as the helper is (no
/// launch pointer); it gets [`STAGE_LIMIT`] and its exit code must be 0.
fn stage_installer(setup: &Path) -> Result<(), String> {
    let mut line = Vec::new();
    writepilot_engine::process::quote_arg_wide(&setup.as_os_str().encode_wide().collect::<Vec<_>>(), &mut line);
    line.extend(" /S /STAGE".encode_utf16());
    let process = start_quiet(setup, line).map_err(|e| format!("the installer does not start: {e}"))?;
    let code = unsafe {
        let r = WaitForSingleObject(process, STAGE_LIMIT.as_millis() as u32);
        let mut code = 0u32;
        let got = GetExitCodeProcess(process, &mut code);
        if r != WAIT_OBJECT_0 {
            let _ = TerminateProcess(process, 1);
        }
        let _ = CloseHandle(process);
        if r != WAIT_OBJECT_0 {
            return Err(format!("the installer did not end in {} s", STAGE_LIMIT.as_secs()));
        }
        got.map_err(|e| e.to_string())?;
        code
    };
    if code != 0 {
        return Err(format!("the installer ended with {code}"));
    }
    Ok(())
}

/// How long the installer may take to unpack itself (about 300 MB).
const STAGE_LIMIT: Duration = Duration::from_secs(300);

/// The helper is a copy of this windowed program that never opens a window: started without
/// `STARTF_FORCEOFFFEEDBACK`, Windows showed the "working in background" pointer for about five seconds, as for the
/// console and preview helpers. `std::process::Command` cannot set the flag, so the helper starts by
/// its own `CreateProcessW`; it inherits no handles (it has no standard streams to take, as before).
const HELPER_START_FLAGS: STARTUPINFOW_FLAGS = STARTF_FORCEOFFFEEDBACK;

/// The command line of the helper: `"<helper>" --apply-update "<install dir>" <pid>`, quoted for `CommandLineToArgvW`.
/// Built from the paths' own UTF-16 units: a path that is not valid Unicode reaches the helper exactly, as it did
/// through `std::process::Command`.
fn helper_command_line(helper: &Path, install: &Path, pid: u32) -> Vec<u16> {
    let mut line = Vec::new();
    writepilot_engine::process::quote_arg_wide(&helper.as_os_str().encode_wide().collect::<Vec<_>>(), &mut line);
    line.extend(" --apply-update ".encode_utf16());
    writepilot_engine::process::quote_arg_wide(&install.as_os_str().encode_wide().collect::<Vec<_>>(), &mut line);
    line.extend(format!(" {pid}").encode_utf16());
    line
}

/// Starts the helper that settles the update of `install` after the process `pid` has ended.
fn start_helper(helper: &Path, install: &Path, pid: u32) -> std::io::Result<()> {
    let process = start_quiet(helper, helper_command_line(helper, install, pid))?;
    let _ = unsafe { CloseHandle(process) };
    Ok(())
}

/// Starts `exe` with the command line `line` without the launch pointer; the process handle is the caller's to close.
fn start_quiet(exe: &Path, mut line: Vec<u16>) -> std::io::Result<HANDLE> {
    line.push(0);
    let si = STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, dwFlags: HELPER_START_FLAGS, ..Default::default() };
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: the command line is a writable NUL-terminated buffer alive for the call; `si` and `info` are valid.
    unsafe {
        CreateProcessW(
            &HSTRING::from(exe.as_os_str()),
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            false,
            PROCESS_CREATION_FLAGS(0),
            None,
            PCWSTR::null(),
            &si,
            &mut info,
        )?;
        let _ = CloseHandle(info.hThread);
    }
    Ok(info.hProcess)
}

/// The helper copy of the new exe in `%TEMP%`.
fn helper_path(version: &str) -> PathBuf {
    let safe: String = version.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-') { c } else { '_' }).collect();
    std::env::temp_dir().join(format!("{HELPER_PREFIX}{safe}.exe"))
}

/// Hands the ready update to the helper and quits as by «Quit» (the engine stops with the process). `why`: `idle`
/// or `tray` / `settings`.
pub fn apply(app: &App, up: &Updater, why: &str) {
    if !up.enabled() {
        return;
    }
    if up.applying.swap(true, Ordering::SeqCst) {
        return;
    }
    let Some(prepared) = lock(&up.prepared).take() else {
        up.applying.store(false, Ordering::SeqCst);
        return;
    };
    let version = prepared.version.clone();
    up.set(app, Status::Applying { version: version.clone() });
    let helper = helper_path(&version);
    let started = std::fs::copy(up.paths.package().join(EXE), &helper).map_err(|e| e.to_string()).and_then(|_| {
        // The helper takes the lock once this process has ended.
        drop(prepared.lock);
        start_helper(&helper, &up.paths.dir, std::process::id()).map_err(|e| e.to_string())
    });
    match started {
        Ok(_) => {
            up.log(json!({"event": "update_apply", "version": version, "why": why}));
            crate::native_crash::exit_intent(crate::native_crash::ExitReason::Update, 0);
            if let Some(shared) = app.shared() {
                shared.control.quit();
            }
            // the window process quits on the way out (`main`)
            app.exit(0);
        }
        Err(e) => {
            up.log(json!({"event": "update_error", "stage": "start helper", "error": e}));
            up.applying.store(false, Ordering::SeqCst);
            // The prepared folder stays; the next check takes the lock again and finds the journal: settled at start.
            up.set(app, Status::Error { message: format!("cannot start the update: {e}") });
        }
    }
}

/// The public installer URL (the Home card of an older state still names it).
pub fn open_installer() -> Result<(), String> {
    crate::system_integration::shell_open(&HSTRING::from(INSTALLER_URL)).map_err(|e| format!("Windows could not open the installer download ({e})"))
}

/// Writes `.update\ready` when this start is the new version the helper waits for.
pub fn mark_ready(install: &Path) {
    let paths = Paths::new(install);
    if let Ok(Some(j)) = Journal::load(&paths)
        && j.phase == Phase::Started
        && let Ok(f) = File::create(paths.ready())
    {
        let _ = f.sync_all();
    }
}

/// What a start does before anything else.
pub enum AtStart {
    Continue,
    /// The helper was started to put the old version back; this process ends now.
    HandedOver,
}

/// At every start of a portable folder: old helper copies go; an unfinished journal is settled (a roll-back needs the
/// program not running, so it goes to a helper copy of this exe). A held lock means a helper is at work and this is
/// the new program it started: nothing to do.
pub fn at_start(install: &Path, local: &Path) -> AtStart {
    remove_old_helpers();
    let paths = Paths::new(install);
    if !paths.update_dir().exists() {
        return AtStart::Continue;
    }
    let Ok(Some(held)) = update::try_lock(&paths) else { return AtStart::Continue };
    let journal = match Journal::load(&paths) {
        Ok(j) => j,
        Err(e) => {
            write_log(local, &mut json!({"event": "update_journal_unreadable", "error": e.to_string()}));
            let _ = update::clean(&paths, &mut NoFaults);
            return AtStart::Continue;
        }
    };
    let what = update::recovery(journal.as_ref(), paths.ready().exists());
    match (what, journal) {
        (Recovery::Nothing, _) | (_, None) => AtStart::Continue,
        (Recovery::Abandon, Some(j)) => {
            write_log(local, &mut json!({"event": "update_recovery", "action": "abandon", "version": j.version}));
            let _ = update::clean(&paths, &mut NoFaults);
            AtStart::Continue
        }
        (Recovery::Finish, Some(mut j)) => {
            let r = update::finish(&paths, &mut j, &mut NoFaults);
            write_log(local, &mut json!({"event": "update_recovery", "action": "finish", "version": j.version, "error": r.err().map(|e| e.to_string())}));
            AtStart::Continue
        }
        (Recovery::RollBack, Some(j)) => {
            write_log(local, &mut json!({"event": "update_recovery", "action": "roll_back", "version": j.version, "phase": j.phase}));
            let helper = helper_path(&format!("recover-{}", std::process::id()));
            let me = std::env::current_exe();
            let started = me.and_then(|me| std::fs::copy(me, &helper)).and_then(|_| {
                drop(held);
                start_helper(&helper, install, std::process::id())
            });
            match started {
                Ok(_) => AtStart::HandedOver,
                Err(e) => {
                    write_log(local, &mut json!({"event": "update_error", "stage": "start recovery helper", "error": e.to_string()}));
                    AtStart::Continue
                }
            }
        }
    }
}

/// `%TEMP%\writepilot-update-*.exe` of earlier updates; a running one cannot be deleted and stays.
fn remove_old_helpers() {
    let me = std::env::current_exe().ok();
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with(HELPER_PREFIX) && name.ends_with(".exe") && me.as_deref() != Some(e.path().as_path()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// `writepilot.exe --apply-update <folder> <pid>`: the helper's exit code, or `None` for a normal start.
pub fn helper_from_args() -> Option<i32> {
    let args: Vec<_> = std::env::args_os().collect();
    if args.get(1).and_then(|a| a.to_str()) != Some("--apply-update") {
        return None;
    }
    let dir = PathBuf::from(args.get(2)?);
    let pid: u32 = args.get(3)?.to_str()?.parse().ok()?;
    Some(helper_main(&dir, pid))
}

/// `%LOCALAPPDATA%\app.writepilot`, the log's folder before the start knows it (`host::data_dirs`).
pub fn local_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(|l| Path::new(&l).join(crate::host::IDENTIFIER)).unwrap_or_default()
}

/// Waits for a process to end, at most `limit`.
fn wait_pid(pid: u32, limit: Duration) -> bool {
    let Ok(h) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }) else { return true };
    let r = unsafe { WaitForSingleObject(h, limit.as_millis().min(u128::from(u32::MAX - 1)) as u32) };
    let _ = unsafe { CloseHandle(h) };
    r == WAIT_OBJECT_0
}

/// Processes whose program lies in `dir` (the old program, its engine), other than this one.
fn processes_in(dir: &Path) -> Vec<u32> {
    let mut found = Vec::new();
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else { return found };
    let prefix = dir.to_string_lossy().to_lowercase();
    let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut more = unsafe { Process32FirstW(snap, &mut e) }.is_ok();
    while more {
        if e.th32ProcessID != std::process::id()
            && let Some(path) = image_of(e.th32ProcessID)
            && Path::new(&path.to_lowercase()).starts_with(&prefix)
        {
            found.push(e.th32ProcessID);
        }
        more = unsafe { Process32NextW(snap, &mut e) }.is_ok();
    }
    let _ = unsafe { CloseHandle(snap) };
    found
}

fn image_of(pid: u32) -> Option<String> {
    let h: HANDLE = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    let r = unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) };
    let _ = unsafe { CloseHandle(h) };
    r.ok()?;
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

/// Until no process runs from `dir`, at most `limit`.
fn wait_folder_free(dir: &Path, limit: Duration) -> bool {
    let until = Instant::now() + limit;
    loop {
        if processes_in(dir).is_empty() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn start_program(dir: &Path) -> std::io::Result<Child> {
    Command::new(dir.join(EXE)).current_dir(dir).spawn()
}

/// The helper: settles the journal of `dir` after the process `pid` has ended, starts the program and ends.
fn helper_main(dir: &Path, pid: u32) -> i32 {
    let local = local_dir();
    let log = |mut line: serde_json::Value| write_log(&local, &mut line);
    let paths = Paths::new(dir);
    if !wait_pid(pid, Duration::from_secs(60)) {
        log(json!({"event": "update_helper", "error": "the program did not end in 60 s"}));
        return 1;
    }
    if !wait_folder_free(dir, Duration::from_secs(30)) {
        log(json!({"event": "update_helper", "error": "a process of the folder still runs after 30 s", "pids": processes_in(dir)}));
        let _ = start_program(dir);
        return 1;
    }
    let until = Instant::now() + Duration::from_secs(30);
    let _held = loop {
        match update::try_lock(&paths) {
            Ok(Some(f)) => break f,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(250)),
            other => {
                log(json!({"event": "update_helper", "error": "the update lock is held", "detail": other.err().map(|e| e.to_string())}));
                let _ = start_program(dir);
                return 1;
            }
        }
    };
    let mut j = match Journal::load(&paths) {
        Ok(Some(j)) => j,
        Ok(None) => {
            let _ = start_program(dir);
            return 0;
        }
        Err(e) => {
            log(json!({"event": "update_helper", "error": format!("the journal cannot be read: {e}")}));
            let _ = start_program(dir);
            return 1;
        }
    };
    let roll_back = |j: &mut Journal, why: String| {
        log(json!({"event": "update_rollback", "version": j.version, "why": why}));
        // The new program's engine ends with it (job object); its files must be free before the old ones come back.
        let _ = wait_folder_free(dir, Duration::from_secs(30));
        if let Err(e) = update::roll_back(&paths, j, &mut NoFaults) {
            log(json!({"event": "update_rollback", "error": e.to_string()}));
        }
        let _ = start_program(dir);
    };
    if j.phase != Phase::Prepared {
        // A start found an unfinished update and handed it here.
        match update::recovery(Some(&j), paths.ready().exists()) {
            Recovery::Finish => {
                let _ = update::finish(&paths, &mut j, &mut NoFaults);
                let _ = start_program(dir);
            }
            _ => {
                let why = format!("unfinished at phase {:?}", j.phase);
                roll_back(&mut j, why);
            }
        }
        return 0;
    }
    let _ = std::fs::remove_file(paths.ready());
    log(json!({"event": "update_replace", "version": j.version}));
    if let Err(e) = update::replace(&paths, &mut j, &mut NoFaults) {
        roll_back(&mut j, format!("replacing failed: {e}"));
        return 1;
    }
    let mut child = match start_program(dir) {
        Ok(c) => c,
        Err(e) => {
            roll_back(&mut j, format!("the new program does not start: {e}"));
            return 1;
        }
    };
    let until = Instant::now() + READY_WAIT;
    loop {
        if paths.ready().exists() {
            let r = update::finish(&paths, &mut j, &mut NoFaults);
            log(json!({"event": "update_done", "version": j.version, "clean_error": r.err().map(|e| e.to_string())}));
            if !paths.is_portable() {
                set_uninstall_version(&j.version);
            }
            return 0;
        }
        if let Ok(Some(code)) = child.try_wait() {
            roll_back(&mut j, format!("the new program ended with {code} before it was ready"));
            return 1;
        }
        if Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            roll_back(&mut j, format!("the new program was not ready in {} s", READY_WAIT.as_secs()));
            return 1;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// The version Windows shows for the installed program (the uninstall entry of `app/installer/writepilot.nsi`), after
/// an update by the installer's `/STAGE`, which writes no registry key. Only an existing entry is changed.
fn set_uninstall_version(version: &str) {
    use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegOpenKeyExW, RegSetValueExW};
    let mut key = HKEY::default();
    // SAFETY: constant key names; `key` is closed below; the value is a NUL-terminated UTF-16 string of its byte size.
    unsafe {
        if RegOpenKeyExW(HKEY_CURRENT_USER, windows::core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\WritePilot"), None, KEY_SET_VALUE, &mut key).is_err() {
            return;
        }
        let data: Vec<u16> = version.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = std::slice::from_raw_parts(data.as_ptr().cast::<u8>(), data.len() * 2);
        let _ = RegSetValueExW(key, windows::core::w!("DisplayVersion"), None, REG_SZ, Some(bytes));
        let _ = RegCloseKey(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_update_helper_starts_without_the_launch_pointer() {
        assert_eq!(HELPER_START_FLAGS.0, 0x80);
        assert!(HELPER_START_FLAGS.contains(STARTF_FORCEOFFFEEDBACK));
    }

    #[test]
    fn the_update_helper_command_line_quotes_paths_with_spaces() {
        let line = helper_command_line(
            Path::new(r"C:\Users\A B\AppData\Local\Temp\writepilot-update-0.1.0.exe"),
            Path::new(r"C:\Apps\Write Pilot"),
            4242,
        );
        assert_eq!(
            String::from_utf16(&line).unwrap(),
            r#""C:\Users\A B\AppData\Local\Temp\writepilot-update-0.1.0.exe" --apply-update "C:\Apps\Write Pilot" 4242"#
        );
        let plain = helper_command_line(Path::new(r"C:\t\h.exe"), Path::new(r"D:\wp"), 7);
        assert_eq!(String::from_utf16(&plain).unwrap(), r"C:\t\h.exe --apply-update D:\wp 7");
    }

    #[test]
    fn the_update_helper_command_line_keeps_a_path_that_is_not_unicode() {
        use std::os::windows::ffi::OsStringExt;
        // `D:\wp` + an unpaired surrogate: `to_string_lossy` made it U+FFFD, a folder that does not exist
        let mut install: Vec<u16> = r"D:\wp".encode_utf16().collect();
        install.push(0xD800);
        let install = PathBuf::from(std::ffi::OsString::from_wide(&install));
        let line = helper_command_line(Path::new(r"C:\t\h.exe"), &install, 7);
        let mut expected: Vec<u16> = r"C:\t\h.exe --apply-update D:\wp".encode_utf16().collect();
        expected.push(0xD800);
        expected.extend(" 7".encode_utf16());
        assert_eq!(line, expected);
    }
}
