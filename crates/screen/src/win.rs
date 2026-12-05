//! Top-level windows: rectangle, executable, monitor and the windows above a target in z-order.

use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HWND, RECT, SetLastError};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Globalization::LCIDToLocaleName;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetThreadDpiAwarenessContext,
    SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayoutList, HKL};
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GW_HWNDPREV, GetAncestor, GetWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
};
use windows::core::PWSTR;
use writepilot_core::screen::{Above, Rect, Window};

/// More windows than any desktop holds: a guard against a z-order chain that changes while it is walked.
const MAX_WINDOWS: usize = 10_000;

/// Makes the calling thread Per-Monitor-V2 DPI aware, as [`crate::Recognizer::snapshot`] needs; true when it is.
pub fn set_thread_per_monitor_v2() -> bool {
    // SAFETY: plain call with a predefined context.
    unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    per_monitor_v2()
}

/// `LOCALE_NAME_MAX_LENGTH` of winnls.h, the terminating NUL included.
const LOCALE_NAME_MAX: usize = 85;

/// Language tags (BCP 47, `ru-RU`) of the user's keyboard layouts, in the system's order without repeats: the
/// recognizer languages after the app rule's language.
pub fn keyboard_languages() -> Vec<String> {
    // SAFETY: the first call returns the count, the second fills a buffer of that length.
    let layouts = unsafe {
        let n = GetKeyboardLayoutList(None).max(0) as usize;
        let mut v = vec![HKL::default(); n];
        let got = GetKeyboardLayoutList(Some(&mut v)).max(0) as usize;
        v.truncate(got);
        v
    };
    let mut tags: Vec<String> = Vec::new();
    for hkl in layouts {
        // the low word of a layout handle is its language identifier
        let langid = (hkl.0 as usize & 0xffff) as u32;
        let mut name = [0u16; LOCALE_NAME_MAX];
        // SAFETY: the buffer outlives the call and its length is passed with it.
        let len = unsafe { LCIDToLocaleName(langid, Some(&mut name), 0) };
        if len > 1 {
            let tag = String::from_utf16_lossy(&name[..len as usize - 1]);
            if !tags.contains(&tag) {
                tags.push(tag);
            }
        }
    }
    tags
}

fn rect(r: RECT) -> Rect {
    Rect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top }
}

/// Whether the calling thread is Per-Monitor-V2 DPI aware: only then are window rectangles and the screen picture in
/// the same physical pixels.
pub fn per_monitor_v2() -> bool {
    // SAFETY: plain queries without pointers.
    unsafe { AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(), DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
        .as_bool()
}

/// The visible frame of a window: the DWM extended frame bounds (without the invisible resize border), or
/// `GetWindowRect` when DWM has none. `None` when both fail; a window may still have an empty frame.
fn frame(hwnd: HWND) -> Option<Rect> {
    let mut r = RECT::default();
    // SAFETY: `r` is a writable RECT and the size passed is its size.
    let dwm = unsafe {
        DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, (&mut r as *mut RECT).cast(), size_of::<RECT>() as u32)
    };
    if dwm.is_ok() {
        return Some(rect(r));
    }
    // SAFETY: `r` is a writable RECT.
    unsafe { GetWindowRect(hwnd, &mut r) }.ok().map(|()| rect(r))
}

/// Full path of the executable of the process that owns `hwnd`; empty when the process cannot be opened.
fn exe(hwnd: HWND) -> String {
    let mut pid = 0u32;
    // SAFETY: `pid` is a valid out pointer for the call.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 {
        return String::new();
    }
    // SAFETY: plain call; the handle is closed below.
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return String::new();
    };
    let mut buf = vec![0u16; 32_768];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` holds `len` UTF-16 units and outlives the call; `process` is a live handle.
    let name = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) };
    // SAFETY: `process` was opened above and is closed once.
    let _ = unsafe { CloseHandle(process) };
    match name {
        Ok(()) => String::from_utf16_lossy(&buf[..len as usize]),
        Err(_) => String::new(),
    }
}

/// A top-level window: its handle as the id, the full path of its executable and its visible frame in physical
/// screen pixels (empty when it cannot be had).
pub fn window(hwnd: HWND) -> Window {
    Window { id: hwnd.0 as usize as u64, app: exe(hwnd), rect: frame(hwnd).unwrap_or_default() }
}

/// The visible frame of the top-level window that holds `hwnd` (`GetAncestor(GA_ROOT)`), physical screen pixels; none
/// when there is no such window or its frame cannot be had.
pub fn root_frame(hwnd: HWND) -> Option<Rect> {
    // SAFETY: plain call without pointers.
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    if root.0.is_null() {
        return None;
    }
    frame(root).filter(|r| r.w > 0 && r.h > 0)
}

/// The whole monitor the window is on (or nearest to), in physical screen pixels.
pub fn monitor_rect(hwnd: HWND) -> Rect {
    // SAFETY: plain call without pointers.
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: `info` is a MONITORINFO with its size set, as the call requires.
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() { rect(info.rcMonitor) } else { Rect::default() }
}

fn cloaked(hwnd: HWND) -> bool {
    let mut value = 0u32;
    // SAFETY: `value` is a writable u32 and the size passed is its size.
    let r = unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut value as *mut u32).cast(), size_of::<u32>() as u32) };
    r.is_ok() && value != 0
}

/// The top-level windows above `hwnd` in z-order that can cover it: visible, not minimized, not cloaked by DWM (a
/// window of another virtual desktop or a suspended store app), not empty. Nearest to the target first. The list is
/// marked incomplete ([`Above::complete`]) when a step of the walk fails with an error, the walk hits
/// [`MAX_WINDOWS`], or a window that can cover the target gives no frame: the capture is then dropped
/// (`writepilot_core::screen::plan_capture_over`).
pub fn windows_above(hwnd: HWND) -> Above {
    let mut out = Above::default();
    let mut current = hwnd;
    for _ in 0..MAX_WINDOWS {
        // `GetWindow` gives NULL both at the top of the z-order and on a failure; only a failure sets the last error.
        // SAFETY: plain calls; `current` is a window handle (a stale one makes `GetWindow` fail).
        let next = unsafe {
            SetLastError(ERROR_SUCCESS);
            GetWindow(current, GW_HWNDPREV)
        };
        let prev = match next {
            Ok(prev) if !prev.is_invalid() => prev,
            Ok(_) => {
                out.complete = true;
                return out;
            }
            Err(e) => {
                out.complete = e.code().is_ok();
                return out;
            }
        };
        current = prev;
        // SAFETY: plain queries on a window handle.
        let shown = unsafe { IsWindowVisible(prev).as_bool() && !IsIconic(prev).as_bool() };
        if !shown || cloaked(prev) {
            continue;
        }
        let Some(r) = frame(prev) else {
            return out;
        };
        if !r.is_empty() {
            out.windows.push(Window { id: prev.0 as usize as u64, app: exe(prev), rect: r });
        }
    }
    out
}
