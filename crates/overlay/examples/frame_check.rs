//! Product pixel regression, run only inside Windows Sandbox:
//! `frame_check [--renderer dcomp|layered] [--record-only]`
//! Captures only its synthetic host window. BGRA files are top-down, 4 bytes/pixel;
//! result.json contains dimensions, timestamps, measured bounds and checks. No user field is read.

#[cfg(not(windows))]
fn main() {
    eprintln!(
        "frame_check needs Windows Sandbox; run the example inside it"
    );
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    if let Err(error) = win::run() {
        eprintln!("frame_check: {error}");
        std::process::exit(1);
    }
}

#[cfg(any(windows, test))]
mod pixels {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Bounds(pub usize, pub usize, pub usize, pub usize);

    impl Bounds {
        #[cfg(windows)]
        pub fn json(self) -> String {
            format!("[{},{},{},{}]", self.0, self.1, self.2, self.3)
        }
    }

    pub fn delta(a: &[u8], b: &[u8]) -> u8 {
        (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap()
    }

    pub fn mask(base: &[u8], image: &[u8]) -> Vec<bool> {
        base.chunks_exact(4)
            .zip(image.chunks_exact(4))
            .map(|(a, b)| delta(a, b) > 16)
            .collect()
    }

    pub fn bounds(mask: &[bool], width: usize) -> Option<Bounds> {
        let mut b = Bounds(width, mask.len() / width, 0, 0);
        for (i, &set) in mask.iter().enumerate() {
            if set {
                b.0 = b.0.min(i % width);
                b.1 = b.1.min(i / width);
                b.2 = b.2.max(i % width + 1);
                b.3 = b.3.max(i / width + 1);
            }
        }
        (b.2 > b.0 && b.3 > b.1).then_some(b)
    }

    /// A presented frame must retain the old or new complete footprint. Missing rows,
    /// pixels at a third location and a blank between visible frames fail independently.
    /// Two pixels of tolerance cover antialiasing at the perimeter, not a clipped glyph row.
    pub fn footprint(actual: &[bool], expected: &[bool], width: usize) -> bool {
        let (Some(a), Some(e)) = (bounds(actual, width), bounds(expected, width)) else {
            return false;
        };
        let close = a.0.abs_diff(e.0) <= 2
            && a.1.abs_diff(e.1) <= 2
            && a.2.abs_diff(e.2) <= 2
            && a.3.abs_diff(e.3) <= 2;
        let count = expected.iter().filter(|&&v| v).count();
        let retained = actual
            .iter()
            .zip(expected)
            .filter(|(a, e)| **a && **e)
            .count();
        let outside = actual
            .iter()
            .zip(expected)
            .filter(|(a, e)| **a && !**e)
            .count();
        close && retained * 100 >= count * 90 && outside * 100 <= count * 10
    }

    /// Projection onto the final ink contrast: 0 is invisible, 1 is the final ink.
    /// Prefix and suffix have separate masks so fading the whole old string also fails.
    pub fn strength(base: &[u8], image: &[u8], final_image: &[u8], selected: &[bool]) -> f64 {
        let (mut dot, mut norm) = (0_f64, 0_f64);
        for (i, &take) in selected.iter().enumerate() {
            if take {
                for c in 0..3 {
                    let reference = f64::from(base[4 * i + c]) - f64::from(final_image[4 * i + c]);
                    let now = f64::from(base[4 * i + c]) - f64::from(image[4 * i + c]);
                    dot += now * reference;
                    norm += reference * reference;
                }
            }
        }
        if norm == 0.0 { 0.0 } else { dot / norm }
    }

    pub fn gradual(values: &[f64]) -> bool {
        let middle: Vec<_> = values
            .iter()
            .copied()
            .filter(|&v| v > 0.03 && v < 0.97)
            .collect();
        middle.len() >= 2
            && middle.iter().any(|&a| middle.iter().any(|&b| b - a > 0.05))
            && values.last().is_some_and(|&v| v > 0.98)
            && values.windows(2).all(|v| v[1] >= v[0] - 0.06)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn rejects_a_clipped_or_moved_presented_frame() {
            let mut expected = vec![false; 400];
            for y in 5..15 {
                for x in 4..12 {
                    expected[y * 20 + x] = true;
                }
            }
            assert!(footprint(&expected, &expected, 20));
            let mut clipped = expected.clone();
            clipped[5 * 20..8 * 20].fill(false);
            assert!(!footprint(&clipped, &expected, 20));
            let mut moved = vec![false; 400];
            for y in 5..15 {
                for x in 8..16 {
                    moved[y * 20 + x] = true;
                }
            }
            assert!(!footprint(&moved, &expected, 20));
            assert!(!footprint(&vec![false; 400], &expected, 20));
        }

        #[test]
        fn abrupt_appearance_or_a_restarted_fade_does_not_pass() {
            assert!(gradual(&[0.0, 0.2, 0.55, 0.8, 1.0]));
            assert!(!gradual(&[0.0, 0.0, 1.0, 1.0]));
            assert!(!gradual(&[1.0, 1.0, 1.0]));
            assert!(!gradual(&[0.2, 0.7, 0.1, 0.8, 1.0]));
        }

        #[test]
        fn strength_measures_pixels_in_the_selected_range() {
            let base = vec![255; 8];
            let final_image = vec![55, 55, 55, 255, 55, 55, 55, 255];
            let frame = vec![55, 55, 55, 255, 155, 155, 155, 255];
            assert_eq!(strength(&base, &frame, &final_image, &[true, false]), 1.0);
            assert_eq!(strength(&base, &frame, &final_image, &[false, true]), 0.5);
            assert_eq!(mask(&base, &final_image), vec![true, true]);
        }
    }
}

#[cfg(windows)]
mod win {
    use super::pixels::{self, Bounds};
    use overlay::{
        FieldFont, Overlay, Placement, Presentation, PresentationKind, PresentationStatus, Rect,
        Renderer, Request, Rgba,
    };
    use std::{
        cell::Cell,
        fs,
        sync::{mpsc, atomic::{AtomicU32, Ordering}},
        thread,
        time::{Duration, Instant},
    };
    use windows::{
        Win32::{
            Foundation::{
                COLORREF, ERROR_SUCCESS, GetLastError, HWND, LPARAM, LRESULT, RECT, SIZE, SetLastError, WPARAM,
            },
            Graphics::{
                Dwm::DwmFlush,
                Gdi::{
                    BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC,
                    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC,
                    GetDeviceCaps, GetStockObject, HBRUSH, RASTERCAPS, ReleaseDC, SRCCOPY,
                    SelectObject, WHITE_BRUSH, BeginPaint, EndPaint, PAINTSTRUCT, CreateFontW,
                    CreateSolidBrush, FillRect, GetTextExtentPoint32W, GetTextMetricsW,
                    SetBkMode, SetTextColor, TextOutW, TEXTMETRICW, TRANSPARENT, InvalidateRect, UpdateWindow,
                },
            },
            System::{
                LibraryLoader::GetModuleHandleW,
                Threading::{GetCurrentProcessId, GetCurrentThreadId},
            },
            UI::{
                Input::KeyboardAndMouse::{SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEINPUT, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP},
                HiDpi::{
                    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
                },
                WindowsAndMessaging::{
                    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW,
                    GetMessageW, GetWindowRect, GetForegroundWindow, SetCursorPos, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
                    TranslateMessage, WM_CLOSE, WM_DESTROY, WM_LBUTTONDOWN, WM_PAINT, WNDCLASSW, WS_CHILD, WS_EX_NOACTIVATE,
                    WS_POPUP, WS_VISIBLE,
                },
            },
        },
        core::{PCWSTR, w},
    };

    const WIDTH: i32 = 700;
    const HEIGHT: i32 = 380;
    const SHORT: &str = "MMMM MMMM";
    const LONG: &str = "MMMM MMMM WWWW WWWW";
    static HOST_CLICKS: AtomicU32 = AtomicU32::new(0);
    static GEOMETRY_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static MISSING_FONT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static NATIVE_LINE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static PLATE_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    const FIELD_PREFIX: &str = "Много текста";
    static FIELD_PREFIX_CURRENT: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    const FIELD_TEXT_X: i32 = 40;
    const FIELD_TEXT_Y: i32 = 170;

    fn field_prefix() -> String {
        let text = FIELD_PREFIX_CURRENT.lock().unwrap();
        if text.is_empty() { FIELD_PREFIX.into() } else { text.clone() }
    }

    fn field_font() -> windows::Win32::Graphics::Gdi::HFONT {
        // Em height deliberately differs from the GDI line height. Qt's observed caret is 32 px.
        unsafe { CreateFontW(-32, if MISSING_FONT.load(Ordering::Relaxed) { 10 } else { 0 }, 0, 0, 400, 0, 0, 0, Default::default(), Default::default(),
            Default::default(), Default::default(), 0, w!("Segoe UI")) }
    }

    // Read-only diagnostics kept in this example so production Windows features stay unchanged.
    // These signatures mirror windows 0.62.2's StationsAndDesktops / RemoteDesktop bindings.
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetProcessWindowStation() -> *mut std::ffi::c_void;
        fn GetThreadDesktop(thread: u32) -> *mut std::ffi::c_void;
        fn OpenInputDesktop(flags: u32, inherit: i32, access: u32) -> *mut std::ffi::c_void;
        fn CloseDesktop(desktop: *mut std::ffi::c_void) -> i32;
        fn GetUserObjectInformationW(
            object: *mut std::ffi::c_void,
            index: i32,
            out: *mut std::ffi::c_void,
            bytes: u32,
            needed: *mut u32,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ProcessIdToSessionId(process: u32, session: *mut u32) -> i32;
    }

    fn object_name(object: *mut std::ffi::c_void) -> String {
        // SAFETY: only UOI_NAME is read into this sized local buffer; a denied handle is logged.
        unsafe {
            if object.is_null() {
                return format!("{{\"name\":null,\"error\":{}}}", GetLastError().0);
            }
            let mut name = [0_u16; 512];
            let mut needed = 0;
            if GetUserObjectInformationW(
                object,
                2,
                name.as_mut_ptr().cast(),
                std::mem::size_of_val(&name) as u32,
                &mut needed,
            ) == 0
            {
                return format!("{{\"name\":null,\"error\":{}}}", GetLastError().0);
            }
            let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            let name = String::from_utf16_lossy(&name[..end]);
            let escaped: String = name
                .chars()
                .map(|c| match c {
                    '"' => "\\\"".into(),
                    '\\' => "\\\\".into(),
                    c if c < ' ' => format!("\\u{:04x}", c as u32),
                    c => c.to_string(),
                })
                .collect();
            format!("{{\"name\":\"{escaped}\",\"error\":0}}")
        }
    }

    fn desktop_metadata() -> String {
        // SAFETY: process/thread queries and read-only desktop handles. No SetThreadDesktop,
        // SwitchDesktop, focus operation, security descriptor or permission change is used.
        unsafe {
            let mut session = 0;
            let session_ok = ProcessIdToSessionId(GetCurrentProcessId(), &mut session) != 0;
            let session_error = if session_ok { 0 } else { GetLastError().0 };
            let station = object_name(GetProcessWindowStation());
            let current = object_name(GetThreadDesktop(GetCurrentThreadId()));
            // DESKTOP_READOBJECTS only. The borrowed current desktop/station must not be closed.
            let input_handle = OpenInputDesktop(0, 0, 1);
            let input = object_name(input_handle);
            if !input_handle.is_null() {
                CloseDesktop(input_handle);
            }
            format!(
                "{{\"session_id\":{},\"session_error\":{session_error},\"window_station\":{station},\"current_desktop\":{current},\"input_desktop\":{input}}}",
                if session_ok {
                    session.to_string()
                } else {
                    "null".into()
                }
            )
        }
    }

    fn await_shell() -> Result<(), String> {
        let started = Instant::now();
        let before = desktop_metadata();
        println!("startup: waiting up to 90 seconds for the Sandbox shell");
        let ready = loop {
            // The shell's taskbar window means the desktop is ready. Finding a window does not activate it.
            if unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) }.is_ok() {
                break true;
            }
            if started.elapsed() >= Duration::from_secs(90) {
                break false;
            }
            thread::sleep(Duration::from_millis(250));
        };
        let ms = started.elapsed().as_millis();
        let after = desktop_metadata();
        fs::write("startup.json", format!("{{\"shell_ready\":{ready},\"wait_ms\":{ms},\"before\":{before},\"after\":{after}}}\n"))
            .map_err(|e| e.to_string())?;
        println!("startup: shell_ready={ready}, wait_ms={ms}; metadata in startup.json");
        if ready {
            Ok(())
        } else {
            Err("Sandbox shell did not become ready; no capture attempted".into())
        }
    }

    struct Host {
        hwnd: usize,
        rect: Rect,
        thread: Option<thread::JoinHandle<()>>,
        capture_checked: Cell<bool>,
    }
    impl Host {
        fn new() -> Result<Self, String> {
            let (tx, rx) = mpsc::sync_channel(1);
            let handle = thread::spawn(move || {
                // SAFETY: this dedicated thread owns all synthetic windows and pumps their messages.
                let result = unsafe { create_host() };
                let alive = result.is_ok();
                let _ = tx.send(result);
                if alive {
                    let mut msg = MSG::default();
                    unsafe {
                        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                }
            });
            let (hwnd, rect) = rx
                .recv_timeout(Duration::from_secs(5))
                .map_err(|e| e.to_string())??;
            Ok(Self {
                hwnd,
                rect,
                thread: Some(handle),
                capture_checked: Cell::new(false),
            })
        }
        fn shot(&self) -> Result<Vec<u8>, String> {
            capture_rect(self.rect, !self.capture_checked.replace(true))
        }
    }

    /// Unscaled screen-to-DIB copy. Capture errors are reported
    /// verbatim; the harness never changes desktops, changes permissions or retries the blit.
    /// CAPTUREBLT is retained: the test must observe composed overlay pixels too.
    fn capture_rect(r: Rect, diagnose: bool) -> Result<Vec<u8>, String> {
        capture_rect_options(r,diagnose,true)
    }

    fn capture_rect_options(r: Rect, diagnose: bool, include_layered: bool) -> Result<Vec<u8>, String> {
        if r.w <= 0 || r.h <= 0 {
            return Err(format!("invalid host capture rectangle: {r:?}"));
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: r.w,
                biHeight: -r.h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: these DCs and the top-down DIB belong to this call. Pixels are copied
        // only after the blit and GdiFlush; every GDI object is released on every path.
        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                return Err(format!(
                    "capture GetDC: {}",
                    windows::core::Error::from_thread()
                ));
            }
            let memory = CreateCompatibleDC(Some(screen));
            if memory.is_invalid() {
                let error = windows::core::Error::from_thread();
                ReleaseDC(None, screen);
                return Err(format!("capture CreateCompatibleDC: {error}"));
            }
            let mut bits = std::ptr::null_mut();
            let dib =
                match CreateDIBSection(Some(memory), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                    Ok(dib) => dib,
                    Err(error) => {
                        let _ = DeleteDC(memory);
                        ReleaseDC(None, screen);
                        return Err(format!("capture CreateDIBSection: {error}"));
                    }
                };
            let old = SelectObject(memory, dib.into());
            let result = (|| {
                if old.is_invalid() || bits.is_null() {
                    return Err(format!(
                        "capture SelectObject/bits: {}",
                        windows::core::Error::from_thread()
                    ));
                }
                let caps = GetDeviceCaps(Some(screen), RASTERCAPS);
                SetLastError(ERROR_SUCCESS);
                let copied = BitBlt(
                    memory,
                    0,
                    0,
                    r.w,
                    r.h,
                    Some(screen),
                    r.x,
                    r.y,
                    if include_layered { SRCCOPY | CAPTUREBLT } else { SRCCOPY },
                );
                let bitblt_error = GetLastError().0;
                if diagnose {
                    fs::write("capture.json", format!(
                        "{{\"screen_rect\":[{},{},{},{}],\"raster_caps\":{caps},\"bitblt_capture_ok\":{},\"bitblt_error\":{bitblt_error}}}\n",
                        r.x, r.y, r.w, r.h, copied.is_ok())).map_err(|e| e.to_string())?;
                }
                copied.map_err(|e| {
                    format!("capture BitBlt at {r:?}, native error {bitblt_error}: {e}")
                })?;
                let _ = GdiFlush();
                let mut bytes =
                    std::slice::from_raw_parts(bits as *const u8, (r.w * r.h * 4) as usize)
                        .to_vec();
                for pixel in bytes.chunks_exact_mut(4) {
                    pixel[3] = 255;
                }
                Ok(bytes)
            })();
            if !old.is_invalid() {
                SelectObject(memory, old);
            }
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(memory);
            ReleaseDC(None, screen);
            result
        }
    }
    impl Drop for Host {
        fn drop(&mut self) {
            // SAFETY: scalar close message to our window, never to the user's application.
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(self.hwnd as *mut _)),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
        }
    }
    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe {
            match msg {
                WM_PAINT if GEOMETRY_MODE.load(Ordering::Relaxed) => {
                    let mut ps = PAINTSTRUCT::default();
                    let dc = BeginPaint(hwnd, &mut ps);
                    let brush = CreateSolidBrush(COLORREF(0x002b2117));
                    let _ = FillRect(dc, &RECT { left: 0, top: 0, right: WIDTH, bottom: HEIGHT }, brush);
                    if PLATE_BUSY.load(Ordering::Relaxed) {
                        let busy = CreateSolidBrush(COLORREF(0x006e645a));
                        for y in (155..235).step_by(8) { for x in (350..675).step_by(8) {
                            if (x+y)/8 % 2 == 0 { let _ = FillRect(dc,&RECT {left:x,top:y,right:x+8,bottom:y+8},busy); }
                        } }
                        let _ = DeleteObject(busy.into());
                    }
                    let font = field_font();
                    let old = SelectObject(dc, font.into());
                    SetBkMode(dc, TRANSPARENT);
                    SetTextColor(dc, COLORREF(0x00ffffff));
                    let text: Vec<_> = field_prefix().encode_utf16().collect();
                    let _ = TextOutW(dc, FIELD_TEXT_X, FIELD_TEXT_Y, &text);
                    SelectObject(dc, old);
                    let _ = DeleteObject(font.into());
                    let _ = DeleteObject(brush.into());
                    let _ = EndPaint(hwnd, &ps);
                    LRESULT(0)
                }
                WM_LBUTTONDOWN => {
                    HOST_CLICKS.fetch_add(1, Ordering::SeqCst);
                    LRESULT(0)
                }
                WM_CLOSE => {
                    let _ = DestroyWindow(hwnd);
                    LRESULT(0)
                }
                WM_DESTROY => {
                    PostQuitMessage(0);
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wp, lp),
            }
        }
    }
    unsafe fn create_host() -> Result<(usize, Rect), String> {
        unsafe {
            let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
            let class = WNDCLASSW {
                hInstance: instance.into(),
                lpfnWndProc: Some(proc),
                lpszClassName: w!("WritePilotFrameCheck"),
                hbrBackground: HBRUSH(GetStockObject(WHITE_BRUSH).0),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err("RegisterClassW failed".into());
            }
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("WritePilotFrameCheck"),
                w!("Synthetic overlay regression"),
                WS_POPUP | WS_VISIBLE,
                100,
                100,
                WIDTH,
                HEIGHT,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .map_err(|e| e.to_string())?;
            if !GEOMETRY_MODE.load(Ordering::Relaxed) { CreateWindowExW(
                Default::default(),
                w!("EDIT"),
                w!("Synthetic field, no user data"),
                WS_CHILD | WS_VISIBLE,
                20,
                240,
                650,
                100,
                Some(hwnd),
                None,
                Some(instance.into()),
                None,
            )
            .map_err(|e| e.to_string())?; }
            let mut rect = RECT::default();
            GetWindowRect(hwnd, &mut rect).map_err(|e| e.to_string())?;
            Ok((
                hwnd.0 as usize,
                Rect {
                    x: rect.left,
                    y: rect.top,
                    w: rect.right - rect.left,
                    h: rect.bottom - rect.top,
                },
            ))
        }
    }

    struct Shot {
        ms: f64,
        end_ms: f64,
        pixels: Vec<u8>,
    }
    struct Check {
        name: String,
        passed: bool,
    }
    struct Report {
        shots: Vec<String>,
        checks: Vec<Check>,
    }
    impl Report {
        fn check(&mut self, name: impl Into<String>, passed: bool) {
            self.checks.push(Check {
                name: name.into(),
                passed,
            });
        }

        fn check_host_bounds(&mut self, name: &str, host: &Host, overlay: &Overlay) -> Result<(), String> {
            if overlay.status().renderer == Renderer::DComp {
                let mut bounds = RECT::default();
                // Check the actual HWND that Window-mode capture can enumerate, not Frame.window
                // (which deliberately reports just the visible suggestion picture).
                unsafe { GetWindowRect(HWND(overlay.frame().hint_hwnd as *mut _), &mut bounds) }
                    .map_err(|e| e.to_string())?;
                let app = host.rect;
                self.check(name, bounds.left == app.x && bounds.top == app.y
                    && bounds.right == app.x + app.w && bounds.bottom == app.y + app.h);
            }
            Ok(())
        }
        fn save(&mut self, name: &str, shots: &[Shot], base: &[u8]) -> Result<(), String> {
            for (i, shot) in shots.iter().enumerate() {
                let file = format!("{name}-{i:03}.bgra");
                fs::write(&file, &shot.pixels).map_err(|e| e.to_string())?;
                let bounds = pixels::bounds(&pixels::mask(base, &shot.pixels), WIDTH as usize)
                    .map(Bounds::json)
                    .unwrap_or_else(|| "null".into());
                self.shots.push(format!("{{\"file\":\"{file}\",\"start_ms\":{:.3},\"end_ms\":{:.3},\"ink_bounds\":{bounds}}}", shot.ms, shot.end_ms));
            }
            Ok(())
        }
    }

    fn request(host: &Host, text: &str, placement: Placement, x: i32, y: i32) -> Request {
        let field = Rect {
            x: host.rect.x + 20,
            y: host.rect.y + 240,
            w: 650,
            h: 100,
        };
        Request { field_id: host.hwnd as u64,
            text: text.into(),
            caret: Some(Rect {
                x: host.rect.x + x,
                y: host.rect.y + y,
                w: 1,
                h: 28,
            }),
            field,
            dpi: 96,
            placement,
            font: Some(FieldFont {
                family: "Segoe UI".into(),
                size_pt: 18.0,
                weight: 400,
                italic: false,
                color: Some(Rgba::rgb(0, 0, 0)),
                guessed: false,
            }),
            line: None,
            line_before: None,
            line_step: None,
            pixel_fit: None,
            free_lines_below: None,
        }
    }
    fn settled(host: &Host, overlay: &Overlay, request: Request) -> Result<Vec<u8>, String> {
        overlay.wait_frame(overlay.show(request), Duration::from_secs(3))?;
        thread::sleep(Duration::from_millis(220));
        // SAFETY: waits for this desktop's compositor before the stable reference, not during sampling.
        unsafe { DwmFlush() }.map_err(|e| e.to_string())?;
        host.shot()
    }

    fn geometry_case(host: &Host, overlay: &Overlay, name: &str) -> Result<(bool, Option<f32>), String> {
        let prefix = field_prefix();
        let (mut size, mut reference_size, mut metrics) = (SIZE::default(), SIZE::default(), TEXTMETRICW::default());
        unsafe {
            let hwnd = HWND(host.hwnd as *mut _);
            let dc = GetDC(Some(hwnd));
            let font = field_font();
            let old = SelectObject(dc, font.into());
            let text: Vec<_> = prefix.encode_utf16().collect();
            let reference: Vec<_> = FIELD_PREFIX.encode_utf16().collect();
            let measured = GetTextExtentPoint32W(dc, &text, &mut size).as_bool()
                && GetTextExtentPoint32W(dc, &reference, &mut reference_size).as_bool()
                && GetTextMetricsW(dc, &mut metrics).as_bool();
            SelectObject(dc, old);
            let _ = DeleteObject(font.into());
            ReleaseDC(Some(hwnd), dc);
            if !measured { return Err("synthetic font measurement failed".into()); }
        }
        let base = host.shot()?;
        let measured_row = MISSING_FONT.load(Ordering::Relaxed) || NATIVE_LINE.load(Ordering::Relaxed);
        let caret_height=if measured_row { metrics.tmHeight } else { 32 };
        let caret = Rect { x: host.rect.x + FIELD_TEXT_X + size.cx, y: host.rect.y + FIELD_TEXT_Y, w: 0, h: caret_height };
        let before = Rect { x: host.rect.x + FIELD_TEXT_X, y: caret.y, w: size.cx, h: caret_height };
        let request = Request { field_id: host.hwnd as u64,
            text: format!(" {FIELD_PREFIX}"), caret: Some(caret),
            field: Rect { x: host.rect.x + 32, y: host.rect.y + 160, w: 650, h: 56 },
            dpi: 216, placement: Placement::Inline,
            font: Some(FieldFont { family: if MISSING_FONT.load(Ordering::Relaxed) { "__WritePilot_Unavailable_Field_Font__".into() } else { "Segoe UI".into() },
                size_pt: if MISSING_FONT.load(Ordering::Relaxed) { 13.0 } else { 0.0 },
                weight: 400, italic: false, color: None, guessed: !MISSING_FONT.load(Ordering::Relaxed) }),
            line: Some(before), line_before: Some((before, prefix)), line_step: None,
            pixel_fit: Some(overlay::PixelFit { range: if MISSING_FONT.load(Ordering::Relaxed) { overlay::FitRange::Line } else { overlay::FitRange::Field },
                required: !MISSING_FONT.load(Ordering::Relaxed) }),
                free_lines_below: None,
        };
        let image = settled(host, overlay, request.clone())?;
        let frame = overlay.frame();
        let file_prefix = if name == "initial" { "geometry".into() } else { format!("geometry-{name}") };
        fs::write(format!("{file_prefix}-before.bgra"), &base).map_err(|e| e.to_string())?;
        fs::write(format!("{file_prefix}-after.bgra"), &image).map_err(|e| e.to_string())?;
        let native_mask: Vec<_> = base.chunks_exact(4).enumerate().map(|(i, p)| {
            i % WIDTH as usize >= FIELD_TEXT_X as usize && i % (WIDTH as usize) < (FIELD_TEXT_X + reference_size.cx) as usize
                && p[0].max(p[1]).max(p[2]) > 100
        }).collect();
        let native = pixels::bounds(&native_mask, WIDTH as usize).ok_or("no synthetic native ink")?;
        let hint = pixels::bounds(&pixels::mask(&base, &image), WIDTH as usize).ok_or("no hint ink")?;
        let source_row_contains_ink = native.1 as i32 >= FIELD_TEXT_Y
            && native.3 as i32 <= FIELD_TEXT_Y+caret_height;
        let mut passed = frame.kind == Some(Placement::Inline) && (native.3 - native.1).abs_diff(hint.3 - hint.1) <= 1
            && (!measured_row || source_row_contains_ink)
            && (!MISSING_FONT.load(Ordering::Relaxed) || (native.3.abs_diff(hint.3) <= 1
                && (native.2-native.0).abs_diff(hint.2-hint.0)<=2
                && frame.font_substituted && frame.fit.as_ref().is_some_and(|f| f.reliable && f.font_size_px.is_some() && f.font_width_scale.is_some())));
        if MISSING_FONT.load(Ordering::Relaxed) {
            passed &= substitute_wrap_recovery(host, overlay, request, &base, native, metrics.tmHeight)?;
        }
        let debug = format!("{frame:?}").replace('\\', "\\\\").replace('"', "\\\"");
        let json = format!("{{\"passed\":{passed},\"width\":{WIDTH},\"height\":{HEIGHT},\"font_em\":32,\"source_row_contains_ink\":{source_row_contains_ink},\"caret_height\":{},\"gdi_line_height\":{},\"gdi_ascent\":{},\"gdi_internal_leading\":{},\"native_ink\":{},\"hint_ink\":{},\"frame\":\"{debug}\"}}\n",
            caret_height, metrics.tmHeight, metrics.tmAscent, metrics.tmInternalLeading, native.json(), hint.json());
        fs::write("result.json", &json).map_err(|e| e.to_string())?;
        fs::write(format!("{file_prefix}.json"), &json).map_err(|e| e.to_string())?;
        println!("{json}");
        Ok((passed, frame.fit.and_then(|fit| fit.font_size_px)))
    }

    fn substitute_wrap_recovery(host: &Host, overlay: &Overlay, mut request: Request,
        base: &[u8], native: Bounds, line_step: i32) -> Result<bool, String> {
        overlay.wait_frame(overlay.hide_at_once(), Duration::from_secs(3))?;
        request.text = format!(" {}", [FIELD_PREFIX; 12].join(" "));
        request.field.h = 190;
        request.line_step = Some(line_step);
        let plan = overlay.plan_wrap(request.clone()).recv_timeout(Duration::from_secs(3))
            .map_err(|e| e.to_string())??;
        let image = settled(host, overlay, request.clone())?;
        let mask = pixels::mask(base, &image);
        let mut bands: Vec<(usize,usize)> = Vec::new();
        for y in 0..HEIGHT as usize {
            if mask[y*WIDTH as usize..(y+1)*WIDTH as usize].iter().any(|&ink|ink) {
                if let Some(last) = bands.last_mut().filter(|last|last.1==y) { last.1=y+1; }
                else { bands.push((y,y+1)); }
            }
        }
        // Twelve native phrases occupy three rows here (3 + 5 + 4). An unscaled
        // substitute needs more rows. Ink bands are observed pixels, not layout output.
        let rows_match = plan.lines == 3 && bands.len() == 3
            && bands.iter().all(|(top,bottom)|(bottom-top).abs_diff(native.3-native.1)<=1)
            && bands[0].1.abs_diff(native.3)<=1
            && bands.windows(2).all(|pair|(pair[1].0-pair[0].0).abs_diff(line_step as usize)<=1);
        let frame = overlay.frame();
        let inside = pixels::bounds(&mask, WIDTH as usize).is_some_and(|bounds| {
            bounds.0 as i32+host.rect.x>=request.field.x && bounds.2 as i32+host.rect.x<=request.field.x+request.field.w
                && bounds.1 as i32+host.rect.y>=request.field.y && bounds.3 as i32+host.rect.y<=request.field.y+request.field.h
        });
        overlay.wait_frame(overlay.simulate_device_loss(), Duration::from_secs(3))?;
        thread::sleep(Duration::from_millis(220));
        unsafe { DwmFlush() }.map_err(|e|e.to_string())?;
        let recovered = host.shot()?;
        let after = overlay.frame();
        let recovery_match = pixels::footprint(&pixels::mask(base,&recovered), &mask, WIDTH as usize)
            && frame.window==after.window && frame.fit==after.fit;
        let redrawn = settled(host,overlay,request)?;
        let redraw_match = pixels::footprint(&pixels::mask(base,&redrawn), &mask, WIDTH as usize);
        fs::write("substitute-wrap.bgra",image).map_err(|e|e.to_string())?;
        fs::write("substitute-wrap-recovered.bgra",recovered).map_err(|e|e.to_string())?;
        fs::write("substitute-wrap-redrawn.bgra",redrawn).map_err(|e|e.to_string())?;
        let passed = rows_match && inside && recovery_match && redraw_match;
        let bands_json = bands.iter().map(|(top,bottom)|format!("[{top},{bottom}]")).collect::<Vec<_>>().join(",");
        let json = format!("{{\"passed\":{passed},\"planned_rows\":{},\"ink_bands\":[{bands_json}],\"rows_match\":{rows_match},\"inside\":{inside},\"recovery_match\":{recovery_match},\"redraw_match\":{redraw_match}}}\n",plan.lines);
        fs::write("substitute-wrap.json",&json).map_err(|e|e.to_string())?;
        println!("{json}");
        Ok(passed)
    }

    fn geometry_check(host: &Host, overlay: &Overlay, growth: bool) -> Result<(), String> {
        let (initial_passed, initial_size) = geometry_case(host, overlay, "initial")?;
        if !growth {
            return if initial_passed { Ok(()) } else { Err("geometry: hint ink must match the field's height".into()) };
        }
        // Let the two-second fit cache expire. Only the prefix changes; the hint and native font stay the same.
        thread::sleep(Duration::from_millis(2100));
        overlay.wait_frame(overlay.hide_at_once(), Duration::from_secs(3))?;
        *FIELD_PREFIX_CURRENT.lock().unwrap() = "Много текста пример".into();
        unsafe {
            let hwnd = HWND(host.hwnd as *mut _);
            let _ = InvalidateRect(Some(hwnd), None, true);
            let _ = UpdateWindow(hwnd);
        }
        thread::sleep(Duration::from_millis(100));
        let (grown_passed, grown_size) = geometry_case(host, overlay, "grown")?;
        let stable = initial_size.zip(grown_size).is_some_and(|(a, b)| (a - b).abs() < 0.01);
        let passed = initial_passed && grown_passed && stable;
        let number = |n: Option<f32>| n.map_or("null".into(), |n| n.to_string());
        let json = format!("{{\"passed\":{passed},\"initial_passed\":{initial_passed},\"grown_passed\":{grown_passed},\"font_size_stable\":{stable},\"initial_size\":{},\"grown_size\":{}}}\n", number(initial_size), number(grown_size));
        fs::write("result.json", &json).map_err(|e| e.to_string())?;
        println!("{json}");
        if passed { Ok(()) } else { Err("growth: unchanged native font must keep its calibrated size".into()) }
    }

    fn plate_check(host: &Host, overlay: &Overlay) -> Result<(), String> {
        let mut request = Request { field_id: host.hwnd as u64, text: "MMMM MMMM".into(),
            caret: Some(Rect { x: host.rect.x+380, y: host.rect.y+170, w: 1, h: 32 }),
            field: Rect { x: host.rect.x+32, y: host.rect.y+160, w: 650, h: 56 }, dpi: 96,
            font: Some(FieldFont { family:"Segoe UI".into(),size_pt:18.0,weight:400,italic:false,
                color:Some(Rgba::rgb(255,255,255)),guessed:false }), placement:Placement::Inline,
            line:None,line_before:None,line_step:None,
            pixel_fit:Some(overlay::PixelFit {range:overlay::FitRange::Line,required:false}), free_lines_below: None };
        let bare_busy = host.shot()?;
        let busy_sent = Instant::now();
        let busy = settled(host,overlay,request.clone())?;
        let busy_ms = overlay.frame().ms_since(busy_sent);
        let busy_tint_pixels = bare_busy.chunks_exact(4).zip(busy.chunks_exact(4))
            .filter(|(base,now)| (0..3).all(|c| u16::from(now[c])+5 < u16::from(base[c]))).count();
        PLATE_BUSY.store(false,Ordering::Relaxed);
        unsafe {
            let hwnd = HWND(host.hwnd as *mut _);
            let _ = InvalidateRect(Some(hwnd),None,true); let _ = UpdateWindow(hwnd);
        }
        thread::sleep(Duration::from_millis(100));
        request.caret.as_mut().unwrap().x += 8;
        let uniform_sent = Instant::now();
        let uniform_held = settled(host,overlay,request.clone())?;
        let held_frame = overlay.frame();
        let uniform_ms = held_frame.ms_since(uniform_sent);
        // Diagnostic only: determine whether GDI can read the underlying native host
        // without showing/hiding a frame or relaxing the plate's sampling confidence.
        let no_captureblt = capture_rect_options(host.rect,false,false)?;
        overlay.wait_frame(overlay.hide_from_capture(true),Duration::from_secs(3))?;
        unsafe { DwmFlush() }.map_err(|e|e.to_string())?;
        let excluded = host.shot()?;
        overlay.wait_frame(overlay.hide_from_capture(false),Duration::from_secs(3))?;
        unsafe { DwmFlush() }.map_err(|e|e.to_string())?;
        request.field.x += 1; request.field.w -= 1;
        let changed_sent = Instant::now();
        let new_field_held = settled(host,overlay,request.clone())?;
        let changed_ms = overlay.frame().ms_since(changed_sent);
        overlay.wait_frame(overlay.hide_at_once(),Duration::from_secs(3))?;
        let fresh_sent = Instant::now();
        let fresh_field = settled(host,overlay,request)?;
        let fresh_ms = overlay.frame().ms_since(fresh_sent);
        let dark_pixels = |pixels: &[u8]| {
            let window = held_frame.window.unwrap();
            pixels.chunks_exact(4).enumerate().filter(|(i,p)| {
                let (x,y) = ((*i % WIDTH as usize) as i32+host.rect.x,(*i / WIDTH as usize) as i32+host.rect.y);
                x >= window.x && x < window.x+window.w && y >= window.y && y < window.y+window.h
                    && [43u8,33,23].iter().enumerate().all(|(c,bg)| u16::from(p[c])+5 < u16::from(*bg))
            }).count()
        };
        let held_dark = dark_pixels(&uniform_held);
        let new_field_dark = dark_pixels(&new_field_held);
        let fresh_dark = dark_pixels(&fresh_field);
        let no_captureblt_dark = dark_pixels(&no_captureblt);
        let excluded_dark = dark_pixels(&excluded);
        for (name,pixels) in [("busy-background",bare_busy),("busy",busy),("uniform-held",uniform_held),
            ("new-field-held",new_field_held),("fresh-field",fresh_field),("without-captureblt",no_captureblt),("excluded",excluded)] {
            fs::write(format!("plate-{name}.bgra"),pixels).map_err(|e|e.to_string())?;
        }
        let passed = busy_tint_pixels>0 && held_dark==0 && new_field_dark==0 && fresh_dark==0;
        let number = |n: Option<f64>| n.map_or("null".into(), |n| n.to_string());
        let json = format!("{{\"passed\":{passed},\"width\":{WIDTH},\"height\":{HEIGHT},\"busy_tint_pixels\":{busy_tint_pixels},\"uniform_held_dark\":{held_dark},\"new_field_held_dark\":{new_field_dark},\"fresh_field_dark\":{fresh_dark},\"without_captureblt_dark\":{no_captureblt_dark},\"excluded_dark\":{excluded_dark},\"busy_frame_ms\":{},\"uniform_refresh_frame_ms\":{},\"new_field_refresh_frame_ms\":{},\"fresh_frame_ms\":{}}}\n",number(busy_ms),number(uniform_ms),number(changed_ms),number(fresh_ms));
        fs::write("result.json",&json).map_err(|e|e.to_string())?;println!("{json}");
        if passed { Ok(()) } else { Err("plate: a busy-to-uniform transition must not retain a dark band".into()) }
    }
    fn sequence(host: &Host, overlay: &Overlay, request: Request) -> Result<Vec<Shot>, String> {
        let start = Instant::now();
        let command = overlay.show(request);
        let mut shots = Vec::new();
        // Capture before wait_frame: otherwise the command's first incorrectly placed frame can be missed.
        for i in 0..24 {
            let target = start + Duration::from_millis(i * 8);
            thread::sleep(target.saturating_duration_since(Instant::now()));
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            let pixels = host.shot()?;
            shots.push(Shot {
                ms,
                end_ms: start.elapsed().as_secs_f64() * 1000.0,
                pixels,
            });
        }
        overlay.wait_frame(command, Duration::from_secs(3))?;
        thread::sleep(Duration::from_millis(160));
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        let pixels = host.shot()?;
        shots.push(Shot {
            ms,
            end_ms: start.elapsed().as_secs_f64() * 1000.0,
            pixels,
        });
        Ok(shots)
    }

    /// Only this test sends commands to this overlay. A hidden-icon command exercises the
    /// real queue without changing the captured host. One unstaged tracked command remains
    /// deferred; all other commands (including revoked ones) must complete. The counter is
    /// a queue-progress assertion only: exact receipts and pixels decide presentation.
    fn handoff_fence(overlay: &Overlay, deferred: u64) -> Result<bool, String> {
        let marker = overlay.hide_icon();
        let completed = marker + 1 - deferred;
        let frame = overlay.wait_frame(completed - 1, Duration::from_secs(3))?;
        println!("handoff queue: marker={marker}, deferred={deferred}, expected={completed}, completed={}", frame.count);
        Ok(frame.count == completed)
    }

    fn await_visible(receipt: &Presentation) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match receipt.status() {
                PresentationStatus::Visible => {
                    println!("handoff receipt: generation={}, kind={:?}, status=Visible", receipt.generation, receipt.kind);
                    return Ok(());
                }
                PresentationStatus::Pending if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(2));
                }
                status => return Err(format!(
                    "tracked generation {} did not become visible: {status:?}",
                    receipt.generation,
                )),
            }
        }
    }

    /// Observe composed frames across the fade interval, checking the native state on
    /// both sides of each capture. Timed spacing is sampling, never the success oracle.
    fn handoff_frames(
        host: &Host,
        invariant: impl Fn() -> bool,
    ) -> Result<(Vec<Shot>, bool), String> {
        let start = Instant::now();
        let mut shots = Vec::new();
        let mut intact = true;
        for i in 0..16 {
            let target = start + Duration::from_millis(i * 16);
            thread::sleep(target.saturating_duration_since(Instant::now()));
            // SAFETY: synchronize this synthetic desktop's composed output before capture.
            unsafe { DwmFlush() }.map_err(|e| e.to_string())?;
            intact &= invariant();
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            let pixels = host.shot()?;
            intact &= invariant();
            shots.push(Shot {
                ms,
                end_ms: start.elapsed().as_secs_f64() * 1000.0,
                pixels,
            });
        }
        Ok((shots, intact))
    }

    fn tracked_handoff(
        host: &Host,
        overlay: &Overlay,
        report: &mut Report,
        base: &[u8],
    ) -> Result<(), String> {
        let current_request = || request(host, SHORT, Placement::Inline, 380, 160);
        // A different position and text make an obsolete draw distinguishable in pixels.
        let old_request = || request(host, LONG, Placement::Inline, 70, 80);
        let blank = |shots: &[Shot]| shots.iter().all(|shot| {
            pixels::mask(base, &shot.pixels).iter().filter(|&&v| v).count() < 8
        });
        overlay.wait_frame(overlay.hide_at_once(), Duration::from_secs(3))?;

        let pending = overlay.show_tracked(current_request(), PresentationKind::Hint);
        let pending_queue = handoff_fence(overlay, 1)?;
        let (shots, pending_state) = handoff_frames(host, || {
            pending.status() == PresentationStatus::Pending && !overlay.frame().visible
        })?;
        report.check("tracked-pending-has-no-surface", pending_queue && pending_state && blank(&shots));
        report.save("tracked-pending", &shots, base)?;

        // Positive control: the same command must really draw once staged. Its pixels
        // also provide an independent reference for the later replacement at this spot.
        pending.stage();
        await_visible(&pending)?;
        let staged_queue = handoff_fence(overlay, 0)?;
        let (shots, staged_state) = handoff_frames(host, || {
            let frame = overlay.frame();
            pending.status() == PresentationStatus::Visible && frame.visible
                && frame.hint_presentation == Some((pending.generation, pending.kind))
        })?;
        let current_mask = pixels::mask(base, &shots.last().unwrap().pixels);
        report.check("tracked-stage-acknowledges-visible-surface", staged_queue && staged_state
            && current_mask.iter().filter(|&&v| v).count() > 40);
        report.save("tracked-staged-control", &shots, base)?;
        overlay.wait_frame(overlay.hide_at_once(), Duration::from_secs(3))?;

        let hidden = overlay.show_tracked(old_request(), PresentationKind::Hint);
        let hidden_deferred = handoff_fence(overlay, 1)?
            && hidden.status() == PresentationStatus::Pending && !overlay.frame().visible;
        overlay.wait_frame(overlay.hide(), Duration::from_secs(3))?;
        let revoked_before_stage = hidden.status() == PresentationStatus::Revoked;
        hidden.stage();
        let hidden_queue = handoff_fence(overlay, 0)?;
        let (shots, hidden_state) = handoff_frames(host, || {
            hidden.status() == PresentationStatus::Revoked && !overlay.frame().visible
        })?;
        report.check("tracked-hide-before-late-stage-stays-blank", hidden_deferred
            && revoked_before_stage && hidden_queue && hidden_state && blank(&shots));
        report.save("tracked-hidden-late-stage", &shots, base)?;

        let old = overlay.show_tracked(old_request(), PresentationKind::Hint);
        let old_deferred = handoff_fence(overlay, 1)?
            && old.status() == PresentationStatus::Pending && !overlay.frame().visible;
        let current = overlay.show_tracked(current_request(), PresentationKind::Fix);
        let replacement_deferred = handoff_fence(overlay, 1)?
            && old.status() == PresentationStatus::Revoked
            && current.status() == PresentationStatus::Pending;
        let (shots, replacement_hidden) = handoff_frames(host, || {
            old.status() == PresentationStatus::Revoked
                && current.status() == PresentationStatus::Pending && !overlay.frame().visible
        })?;
        let replacement_blank = blank(&shots);
        report.save("tracked-replacement-pending", &shots, base)?;
        current.stage();
        await_visible(&current)?;
        let current_queue = handoff_fence(overlay, 0)?;
        let current_state = || {
            let frame = overlay.frame();
            old.status() == PresentationStatus::Revoked
                && current.status() == PresentationStatus::Visible && frame.visible
                && frame.hint_presentation == Some((current.generation, current.kind))
        };
        let (shots, replacement_state) = handoff_frames(host, current_state)?;
        report.check("tracked-replacement-current-frame-visible", old_deferred
            && replacement_deferred && replacement_hidden && replacement_blank
            && current_queue && replacement_state
            && pixels::footprint(&pixels::mask(base, &shots.last().unwrap().pixels),
                &current_mask, WIDTH as usize));
        report.save("tracked-replacement", &shots, base)?;

        old.stage();
        let late_queue = handoff_fence(overlay, 0)?;
        let (shots, late_state) = handoff_frames(host, current_state)?;
        report.check("tracked-replacement-late-old-cannot-reveal", late_queue && late_state
            && shots.iter().all(|shot| pixels::footprint(&pixels::mask(base, &shot.pixels),
                &current_mask, WIDTH as usize)));
        report.save("tracked-replacement-late-old", &shots, base)?;
        overlay.wait_frame(overlay.hide_at_once(), Duration::from_secs(3))?;
        Ok(())
    }

    pub fn run() -> Result<(), String> {
        let args: Vec<_> = std::env::args().skip(1).collect();
        let (mut renderer, mut record_only, mut geometry_only, mut growth_only, mut plate_only) = (Renderer::DComp, false, false, false, false);
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--record-only" => record_only = true,
                "--geometry" => geometry_only = true,
                "--missing-font" => { geometry_only = true; MISSING_FONT.store(true, Ordering::Relaxed);
                    *FIELD_PREFIX_CURRENT.lock().unwrap()=format!("{FIELD_PREFIX} {FIELD_PREFIX}"); },
                "--growth" => { geometry_only = true; growth_only = true; },
                "--native-font-growth" => { geometry_only = true; growth_only = true; NATIVE_LINE.store(true, Ordering::Relaxed); },
                "--plate" => { geometry_only = true; plate_only = true; },
                "--renderer" => {
                    i += 1;
                    renderer = match args.get(i).map(String::as_str) {
                        Some("dcomp") => Renderer::DComp,
                        Some("layered") => Renderer::Layered,
                        _ => return Err("--renderer needs dcomp or layered".into()),
                    };
                }
                _ => return Err(format!("unknown argument {}", args[i])),
            }
            i += 1;
        }
        // SAFETY: before any window on any thread, so coordinates and captured pixels share physical units.
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
            .map_err(|e| e.to_string())?;
        await_shell()?;
        GEOMETRY_MODE.store(geometry_only, Ordering::Relaxed);
        PLATE_BUSY.store(plate_only,Ordering::Relaxed);
        let host = Host::new()?;
        thread::sleep(Duration::from_millis(150));
        let base = host.shot()?;
        fs::write("background.bgra", &base).map_err(|e| e.to_string())?;
        let overlay = Overlay::start(renderer).map_err(|e| format!("{e:?}"))?;
        if plate_only { return plate_check(&host,&overlay); }
        if geometry_only { return geometry_check(&host, &overlay, growth_only); }
        let mut report = Report {
            shots: vec![],
            checks: vec![],
        };
        let mut previous = settled(
            &host,
            &overlay,
            request(&host, SHORT, Placement::Inline, 80, 280),
        )?;
        fs::write("initial.bgra", &previous).map_err(|e| e.to_string())?;
        let first = pixels::bounds(&pixels::mask(&base, &previous), WIDTH as usize)
            .ok_or("initial hint has no visible pixels")?;
        report.check_host_bounds("window-capture-host-is-application-frame", &host, &overlay)?;
        // Both placement switches and width/height changes happen while already visible.
        for (index, (text, kind, x, y)) in [
            ("WWWW WWWW MMMM MMMM", Placement::Mirror, 80, 280),
            (SHORT, Placement::Inline, 180, 290),
            ("WWWW WWWW\ngjpqy MMMM MMMM", Placement::Mirror, 180, 290),
            (SHORT, Placement::Inline, 110, 270),
        ]
        .into_iter()
        .enumerate()
        {
            let name = format!("transition-{index}");
            let shots = sequence(&host, &overlay, request(&host, text, kind, x, y))?;
            let final_image = &shots.last().unwrap().pixels;
            report.check_host_bounds(&format!("{name}-window-capture-bounds-stay-on-app"), &host, &overlay)?;
            let old_mask = pixels::mask(&base, &previous);
            let final_mask = pixels::mask(&base, final_image);
            let intact = shots.iter().all(|s| {
                let actual = pixels::mask(&base, &s.pixels);
                pixels::footprint(&actual, &old_mask, WIDTH as usize)
                    || pixels::footprint(&actual, &final_mask, WIDTH as usize)
            });
            report.check(format!("{name}-no-transient-move-or-clipping"), intact);
            let b = pixels::bounds(&final_mask, WIDTH as usize)
                .ok_or("transition produced no pixels")?;
            report.check(
                format!("{name}-final-position"),
                if kind == Placement::Inline {
                    b.0.abs_diff(first.0 + (x - 80) as usize) <= 2
                        && (b.1 as i32 - first.1 as i32 - (y - 280)).abs() <= 2
                        && (b.3 - b.1).abs_diff(first.3 - first.1) <= 2
                } else {
                    b.3 <= y as usize + 3
                        && b.1 + 10 < y as usize
                        && b.2 < WIDTH as usize
                        && b.0 < b.2
                },
            );
            report.save(&name, &shots, &base)?;
            previous = final_image.clone();
        }
        // Test both rendering styles. Prefix geometry is unchanged while new words stream in.
        for (name, placement) in [
            ("inline-tail", Placement::Inline),
            ("panel-tail", Placement::Mirror),
        ] {
            let before = settled(&host, &overlay, request(&host, SHORT, placement, 80, 280))?;
            let before_mask = pixels::mask(&base, &before);
            let prefix_bounds =
                pixels::bounds(&before_mask, WIDTH as usize).ok_or("missing prefix")?;
            let shots = sequence(&host, &overlay, request(&host, LONG, placement, 80, 280))?;
            let final_image = &shots.last().unwrap().pixels;
            // Dark letter cores only: shadows and the panel's tint cannot count as tail text.
            let ink: Vec<_> = final_image
                .chunks_exact(4)
                .enumerate()
                .map(|(i, p)| {
                    p[0] < 170
                        && p[1] < 170
                        && p[2] < 170
                        && pixels::delta(&base[i * 4..i * 4 + 4], p) > 40
                })
                .collect();
            let suffix: Vec<_> = ink
                .iter()
                .enumerate()
                .map(|(i, &v)| v && i % WIDTH as usize > prefix_bounds.2 + 3)
                .collect();
            let prefix: Vec<_> = ink
                .iter()
                .zip(&before_mask)
                .map(|(&a, &b)| a && b)
                .collect();
            let values: Vec<_> = shots
                .iter()
                .map(|s| pixels::strength(&base, &s.pixels, final_image, &suffix))
                .collect();
            let stable_prefix = shots
                .iter()
                .all(|s| pixels::strength(&base, &s.pixels, final_image, &prefix) > 0.90);
            report.check(
                format!("{name}-visible-tail"),
                suffix.iter().filter(|&&v| v).count() > 40,
            );
            report.check(
                format!("{name}-gradual-new-words"),
                pixels::gradual(&values),
            );
            report.check(format!("{name}-prefix-stays-visible"), stable_prefix);
            fs::write(format!("{name}-strength.json"), format!("{:?}\n", values))
                .map_err(|e| e.to_string())?;
            report.save(name, &shots, &base)?;
        }
        // Test the actual composed surface and input routing, not just window styles.
        overlay.wait_frame(overlay.hide(), Duration::from_secs(3))?;
        let foreground = unsafe { GetForegroundWindow() };
        let shown = settled(&host, &overlay, request(&host, SHORT, Placement::Inline, 70, 130))?;
        report.check("show-does-not-activate", unsafe { GetForegroundWindow() } == foreground);
        let visible_ink = pixels::mask(&base, &shown);
        report.check("capture-reference-has-hint", visible_ink.iter().filter(|&&v| v).count() > 40);
        overlay.wait_frame(overlay.hide_from_capture(true), Duration::from_secs(3))?;
        thread::sleep(Duration::from_millis(100));
        unsafe { DwmFlush() }.map_err(|e| e.to_string())?;
        let hidden = host.shot()?;
        report.check("capture-excludes-visible-hint", overlay.frame().visible
            && overlay.status().capture_exclusion_unavailable.is_none()
            && pixels::mask(&base, &hidden).iter().filter(|&&v| v).count() < 8);
        report.save("capture-excluded", &[Shot { ms: 0.0, end_ms: 0.0, pixels: hidden }], &base)?;
        overlay.wait_frame(overlay.hide_from_capture(false), Duration::from_secs(3))?;
        thread::sleep(Duration::from_millis(100));
        unsafe { DwmFlush() }.map_err(|e| e.to_string())?;
        let restored = host.shot()?;
        report.check("capture-toggle-restores-hint", pixels::footprint(&pixels::mask(&base, &restored), &visible_ink, WIDTH as usize));
        let rect = overlay.frame().window.ok_or("visible hint has no window rectangle")?;
        let before_clicks = HOST_CLICKS.load(Ordering::SeqCst);
        unsafe { SetCursorPos(rect.x + rect.w / 2, rect.y + rect.h / 2) }.map_err(|e| e.to_string())?;
        let click = [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP].map(|flags| INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 { mi: MOUSEINPUT { dwFlags: flags, ..Default::default() } },
        });
        let sent = unsafe { SendInput(&click, size_of::<INPUT>() as i32) };
        let deadline = Instant::now() + Duration::from_secs(2);
        while HOST_CLICKS.load(Ordering::SeqCst) == before_clicks && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        report.check("hint-passes-physical-mouse-click", sent == 2 && HOST_CLICKS.load(Ordering::SeqCst) == before_clicks + 1);
        report.check(
            "requested-renderer-active",
            overlay.status().renderer == renderer,
        );
        tracked_handoff(&host, &overlay, &mut report, &base)?;
        let renderer = overlay.status().renderer;
        let retired = overlay.input_clear_handle();
        drop(overlay);
        report.check("renderer-retirement-clears-old-visual-windows",
            retired.clear_for_input().status() == overlay::InputClearanceStatus::Cleared);
        let until = Instant::now() + Duration::from_secs(1);
        while !retired.dispatcher_rundown_complete() && Instant::now() < until {
            thread::sleep(Duration::from_millis(5));
        }
        report.check("renderer-dispatcher-rundown-completes", retired.dispatcher_rundown_complete());
        let passed = report.checks.iter().all(|c| c.passed);
        let checks = report
            .checks
            .iter()
            .map(|c| format!("{{\"name\":\"{}\",\"passed\":{}}}", c.name, c.passed))
            .collect::<Vec<_>>()
            .join(",\n");
        let r = host.rect;
        fs::write("result.json", format!("{{\"passed\":{passed},\"record_only\":{record_only},\"renderer\":\"{}\",\"width\":{WIDTH},\"height\":{HEIGHT},\"screen_rect\":[{},{},{},{}],\"pixel_format\":\"BGRA8-top-down\",\"checks\":[{checks}],\"frames\":[{}]}}\n", renderer.name(), r.x,r.y,r.w,r.h,report.shots.join(",\n"))).map_err(|e| e.to_string())?;
        for check in &report.checks {
            println!(
                "{}: {}",
                if check.passed { "PASS" } else { "FAIL" },
                check.name
            );
        }
        println!(
            "SUMMARY: frame_check {passed}, {} frames captured inside synthetic window",
            report.shots.len()
        );
        if passed || record_only {
            Ok(())
        } else {
            Err("pixel checks failed; see result.json and BGRA frames".into())
        }
    }
}
