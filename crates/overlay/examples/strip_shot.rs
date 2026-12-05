//! Picture of the suggestion strip, run on a dedicated test desktop, never on a working desktop:
//!
//! `strip_shot [--scale PERCENT] [--out DIR] [--hold-ms MS]`
//!
//! A synthetic full-screen "field", as a text editor shows it: a page of text in Segoe UI (white page with black text,
//! or a dark page #1E1E1E with light text), one line typed up to the caret, the caret drawn. Over it the product's
//! overlay draws the grey hint at the caret (a hint request in the line, in the page's font) and the strip under the
//! caret (a `ListRequest` with `strip: true`, rows built the way `runtime::view::to_list_request` builds them from the
//! core's strip). Two scenes:
//!
//! - no typo: «Привет, как прошла встреч», hint «а вчера?», places 1 (the mark, narrow), 2 «встреча» (marked), 3 «встречи», 4 🤝 (numbered without gaps);
//! - typo: «Ну приьвет», the fix drawn as the hint (as `show_fix` draws it), the mark, «приьвет» in guillemets,
//!   the fix (marked), the core speller's second fix when it has one, 👋; plus `strip-notypo-pinned.bmp`, the strip at
//!   a dragged place far from the caret (`ListRequest::at`).
//!
//! Each scene on each page in the light and in the dark Windows theme; after each frame the whole screen is copied
//! (`BitBlt` with `CAPTUREBLT`, what DWM composed) into `strip-<scene>-<theme>-<page>.bmp`. `result.json`: DPI, the
//! caret, the hint and strip rectangles, the place texts, renderer, why the blur is unavailable. No user field is
//! read; the theme value and the scale are restored.

#[cfg(not(windows))]
fn main() {
    eprintln!("strip_shot: Windows only (test desktop)");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    match win::run() {
        Ok(()) => {}
        Err(error) => {
            eprintln!("strip_shot: {error}");
            std::process::exit(1);
        }
    }
}

#[cfg(windows)]
mod win {
    use overlay::{FieldFont, ListRequest, ListRow, Overlay, Placement, Rect, Renderer, Request, Rgba};
    use std::{
        fmt::Write as _,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
        time::Duration,
    };
    use windows::{
        Win32::{
            Devices::Display::{
                DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_DEVICE_INFO_TYPE, DISPLAYCONFIG_MODE_INFO,
                DISPLAYCONFIG_PATH_INFO, DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo,
                GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
            },
            Foundation::{COLORREF, HWND, LPARAM, LRESULT, LUID, RECT, SIZE, WPARAM},
            Graphics::{
                Dwm::DwmFlush,
                Gdi::{
                    BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
                    CreateFontW, CreateSolidBrush, DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint, FillRect, GdiFlush,
                    GetDC, GetTextExtentPoint32W, GetTextMetricsW, HDC, HFONT, HGDIOBJ, InvalidateRect, PAINTSTRUCT,
                    ReleaseDC, SRCCOPY, SelectObject, SetBkMode, SetTextColor, TEXTMETRICW, TRANSPARENT, TextOutW,
                    UpdateWindow,
                },
            },
            System::{
                LibraryLoader::GetModuleHandleW,
                Registry::{
                    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, RRF_RT_REG_DWORD, RegCloseKey,
                    RegGetValueW, RegOpenKeyExW, RegSetValueExW,
                },
            },
            UI::{
                HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetProcessDpiAwarenessContext},
                WindowsAndMessaging::{
                    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetSystemMetrics, HWND_TOPMOST,
                    MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SWP_SHOWWINDOW,
                    SetWindowPos, TranslateMessage, WM_PAINT, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
                    WS_VISIBLE,
                },
            },
        },
        core::{PCWSTR, w},
    };

    /// The page's text: lines before the field line, then lines after it (under the strip, for the blur).
    const BEFORE: [&str; 4] = [
        "Заметки к звонку в четверг",
        "",
        "Вопросы по проекту: сроки, бюджет и кто отвечает за выпуск.",
        "",
    ];
    const AFTER: [&str; 8] = [
        "",
        "Список дел на неделю: поправить отчёт, созвониться с командой,",
        "отправить письмо поставщику и проверить счета за ноябрь.",
        "Code: let strip = overlay.show_list(request);",
        "Последняя строка страницы с цифрами 0123456789 и ссылками.",
        "Ещё одна строка текста, чтобы под полосой было что размыть.",
        "Синонимы: изменения, корректировки, редактирования, улучшения.",
        "Конец страницы.",
    ];
    /// Line of the field on the page (0-based).
    const FIELD_LINE: i32 = 4;

    struct Scene {
        name: &'static str,
        typed: &'static str,
    }

    const SCENES: [Scene; 2] = [
        Scene { name: "notypo", typed: "Привет, как прошла встреч" },
        Scene { name: "typo", typed: "Ну приьвет" },
    ];

    static SCENE: AtomicUsize = AtomicUsize::new(0);
    static DARK_PAGE: AtomicBool = AtomicBool::new(false);
    static mut DPI: u32 = 96;

    /// (page background, ink) as COLORREF (0x00BBGGRR).
    fn page_colors(dark: bool) -> (u32, u32) {
        if dark { (0x1E1E1E, 0xD4D4D4) } else { (0xFFFFFF, 0x202020) }
    }

    struct Args {
        scale: Option<u32>,
        out: String,
        hold_ms: u64,
    }

    fn args() -> Result<Args, String> {
        let mut a = Args { scale: None, out: ".".into(), hold_ms: 0 };
        let mut it = std::env::args().skip(1);
        while let Some(flag) = it.next() {
            let mut value = || it.next().ok_or(format!("{flag} needs a value"));
            match flag.as_str() {
                "--scale" => a.scale = Some(value()?.parse().map_err(|e| format!("--scale: {e}"))?),
                "--out" => a.out = value()?,
                "--hold-ms" => a.hold_ms = value()?.parse().map_err(|e| format!("--hold-ms: {e}"))?,
                other => return Err(format!("unknown argument {other}")),
            }
        }
        Ok(a)
    }

    // --- the monitor scale (undocumented packets -3 and -4) ---

    const SCALES: [u32; 12] = [100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

    #[repr(C)]
    struct GetScale {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
        min_rel: i32,
        cur_rel: i32,
        max_rel: i32,
    }

    #[repr(C)]
    struct SetScale {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
        rel: i32,
    }

    fn source() -> Result<(LUID, u32), String> {
        let (mut np, mut nm) = (0u32, 0u32);
        // SAFETY: valid output counters.
        let r = unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm) };
        if r.0 != 0 {
            return Err(format!("GetDisplayConfigBufferSizes {}", r.0));
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        // SAFETY: buffers sized by the counters above.
        let r = unsafe { QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None) };
        if r.0 != 0 || np == 0 {
            return Err(format!("QueryDisplayConfig {} paths {np}", r.0));
        }
        Ok((paths[0].sourceInfo.adapterId, paths[0].sourceInfo.id))
    }

    /// (recommended index, current index, min rel, max rel).
    fn scale_now() -> Result<(i32, i32, i32, i32), String> {
        let (adapterId, id) = source()?;
        let mut p = GetScale {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(-3), size: std::mem::size_of::<GetScale>() as u32, adapterId, id },
            min_rel: 0,
            cur_rel: 0,
            max_rel: 0,
        };
        // SAFETY: the packet starts with the header and is `size` bytes long.
        let r = unsafe { DisplayConfigGetDeviceInfo(&mut p.header) };
        if r != 0 {
            return Err(format!("DisplayConfigGetDeviceInfo(-3) = {r}"));
        }
        let recommended = p.min_rel.abs();
        Ok((recommended, recommended + p.cur_rel, p.min_rel, p.max_rel))
    }

    fn set_scale(index: i32) -> Result<(), String> {
        let (recommended, _, min_rel, max_rel) = scale_now()?;
        let rel = index - recommended;
        if rel < min_rel || rel > max_rel {
            return Err(format!("scale index {index} outside {}..={}", recommended + min_rel, recommended + max_rel));
        }
        let (adapterId, id) = source()?;
        let p = SetScale {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER { r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(-4), size: std::mem::size_of::<SetScale>() as u32, adapterId, id },
            rel,
        };
        // SAFETY: the packet starts with the header and is `size` bytes long.
        let r = unsafe { DisplayConfigSetDeviceInfo(&p.header) };
        if r != 0 { Err(format!("DisplayConfigSetDeviceInfo(-4) = {r}")) } else { Ok(()) }
    }

    // --- the Windows theme value the overlay reads (`AppsUseLightTheme`) ---

    const PERSONALIZE: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");

    fn light_theme() -> Option<u32> {
        let mut value = 0u32;
        let mut size = 4u32;
        // SAFETY: a u32 buffer of `size` bytes.
        let status = unsafe {
            RegGetValueW(HKEY_CURRENT_USER, PERSONALIZE, w!("AppsUseLightTheme"), RRF_RT_REG_DWORD, None,
                Some(&mut value as *mut u32 as *mut _), Some(&mut size))
        };
        status.is_ok().then_some(value)
    }

    fn set_light_theme(value: u32) -> Result<(), String> {
        let mut key = HKEY::default();
        // SAFETY: plain registry calls on our own key handle.
        unsafe {
            RegOpenKeyExW(HKEY_CURRENT_USER, PERSONALIZE, None, KEY_READ | KEY_WRITE, &mut key).ok().map_err(|e| e.to_string())?;
            let r = RegSetValueExW(key, w!("AppsUseLightTheme"), None, REG_DWORD, Some(&value.to_le_bytes()));
            let _ = RegCloseKey(key);
            r.ok().map_err(|e| e.to_string())
        }
    }


    // --- the synthetic page ---

    /// The page's font size in pixels: 11 pt, as a text editor at this DPI.
    fn line_px(dpi: u32) -> i32 {
        (11.0 * dpi as f32 / 72.0).round() as i32
    }

    fn page_font(px: i32) -> HFONT {
        // SAFETY: a plain GDI font, released by the caller.
        unsafe {
            CreateFontW(-px, 0, 0, 0, 400, 0, 0, 0, Default::default(), Default::default(), Default::default(),
                Default::default(), 0, w!("Segoe UI"))
        }
    }

    /// Left margin, line step and the text's left x of the page.
    fn layout(dpi: u32) -> (i32, i32) {
        let px = line_px(dpi);
        (px * 3, px * 2)
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    /// Width of `text` and the font's (ascent, height) in the page font, pixels.
    fn measure(dc: HDC, text: &str) -> (i32, i32, i32) {
        // SAFETY: GDI measurement on a DC with the page font selected.
        unsafe {
            let mut size = SIZE::default();
            let _ = GetTextExtentPoint32W(dc, &wide(text), &mut size);
            let mut tm = TEXTMETRICW::default();
            let _ = GetTextMetricsW(dc, &mut tm);
            (size.cx, tm.tmAscent, tm.tmHeight)
        }
    }

    extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if msg != WM_PAINT {
            // SAFETY: default processing of our own window.
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        // SAFETY: WM_PAINT of our window; GDI objects are created and released here.
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let (w, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let dpi = DPI;
            let px = line_px(dpi);
            let (left, step) = layout(dpi);
            let dark = DARK_PAGE.load(Ordering::Relaxed);
            let (bg, ink) = page_colors(dark);
            let brush = CreateSolidBrush(COLORREF(bg));
            FillRect(dc, &RECT { left: 0, top: 0, right: w, bottom: h }, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            let font = page_font(px);
            let old = SelectObject(dc, HGDIOBJ(font.0));
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(ink));
            let typed = SCENES[SCENE.load(Ordering::Relaxed)].typed;
            let lines = BEFORE.iter().copied().chain([typed]).chain(AFTER.iter().copied());
            for (i, line) in lines.enumerate() {
                let y = step + i as i32 * step;
                if y + px >= h { break; }
                let _ = TextOutW(dc, left, y, &wide(line));
            }
            // the caret: 2 px of ink at the end of the typed line, the font's height
            let (width, _, height) = measure(dc, typed);
            let caret = RECT { left: left + width, top: step + FIELD_LINE * step, right: left + width + (dpi as i32 / 96).max(1) * 2,
                bottom: step + FIELD_LINE * step + height };
            let brush = CreateSolidBrush(COLORREF(ink));
            FillRect(dc, &caret, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(font.0));
            let _ = EndPaint(hwnd, &ps);
        }
        LRESULT(0)
    }

    /// The typed line's rectangle and the caret's, physical screen pixels (the window is at 0,0 full screen).
    fn field_rects(hwnd: HWND, dpi: u32, typed: &str) -> (Rect, Rect) {
        let (left, step) = layout(dpi);
        // SAFETY: a window DC with the page font, released here.
        let (width, _ascent, height) = unsafe {
            let dc = GetDC(Some(hwnd));
            let font = page_font(line_px(dpi));
            let old = SelectObject(dc, HGDIOBJ(font.0));
            let m = measure(dc, typed);
            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(font.0));
            ReleaseDC(Some(hwnd), dc);
            m
        };
        let y = step + FIELD_LINE * step;
        (Rect { x: left, y, w: width, h: height }, Rect { x: left + width, y, w: 1, h: height })
    }

    /// The strip's rows for a scene, as `runtime::view::to_list_request` builds them from the core's strip: the lead
    /// is the place number, place 0 the mark, place 4 the emoji; `selected` is place 2. Place 3 of the typo scene is
    /// the core speller's second fix (none, no place 3).
    fn strip_rows(scene: &Scene) -> (Vec<(String, String)>, Option<String>) {
        if scene.name == "notypo" {
            let places = [("0", ""), ("2", "встреча"), ("3", "встречи"), ("4", "\u{1F91D}")];
            return (places.iter().map(|(l, t)| (l.to_string(), t.to_string())).collect(), None);
        }
        let typo = writepilot_core::typo::Speller::builtin().check(scene.typed, "");
        let (typed, fix, second) = match &typo {
            Some(t) => (t.typed.trim().to_string(), t.fix.clone().unwrap_or_default(), t.second.clone()),
            None => ("приьвет".into(), "привет".into(), None),
        };
        let mut places = vec![("0".to_string(), String::new()), ("1".into(), format!("«{typed}»")), ("2".into(), fix.trim().to_string())];
        if let Some(s) = &second { places.push(("3".into(), s.trim().to_string())); }
        places.push(("4".into(), "\u{1F44B}".into()));
        (places, typo.map(|t| format!("typed={:?} fix={:?} second={:?}", t.typed, t.fix, t.second)))
    }

    fn to_rows(places: &[(String, String)]) -> Vec<ListRow> {
        // the core numbers the shown places 1, 2, 3… without gaps; the key is the place
        places.iter().enumerate().map(|(i, (place, text))| ListRow { lead: (i + 1).to_string(), main: text.clone(), mark: place == "0", emoji: place == "4" }).collect()
    }

    fn pump() {
        let mut msg = MSG::default();
        // SAFETY: the message loop of this thread's own window.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    fn settle(ms: u64) {
        let until = std::time::Instant::now() + Duration::from_millis(ms);
        while std::time::Instant::now() < until {
            pump();
            std::thread::sleep(Duration::from_millis(15));
        }
        // SAFETY: waits for the next DWM composition.
        let _ = unsafe { DwmFlush() };
    }

    /// The whole screen as DWM composed it, written as a 32-bit top-down BMP.
    fn shot(path: &str) -> Result<(), String> {
        // SAFETY: GDI calls on DCs and a DIB owned here; released before return.
        unsafe {
            let (w, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let mut info = BITMAPINFO::default();
            info.bmiHeader = BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h,
                biPlanes: 1, biBitCount: 32, ..Default::default() };
            let mut bits = std::ptr::null_mut();
            let dib = CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0).map_err(|e| e.to_string())?;
            let old = SelectObject(mem, HGDIOBJ(dib.0));
            let copied = BitBlt(mem, 0, 0, w, h, Some(screen), 0, 0, SRCCOPY | CAPTUREBLT);
            let _ = GdiFlush();
            let pixels = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec();
            SelectObject(mem, old);
            let _ = DeleteObject(HGDIOBJ(dib.0));
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            copied.map_err(|e| format!("BitBlt: {e}"))?;
            let mut file = Vec::with_capacity(54 + pixels.len());
            file.extend_from_slice(b"BM");
            file.extend_from_slice(&((54 + pixels.len()) as u32).to_le_bytes());
            file.extend_from_slice(&0u32.to_le_bytes());
            file.extend_from_slice(&54u32.to_le_bytes());
            file.extend_from_slice(&40u32.to_le_bytes());
            file.extend_from_slice(&w.to_le_bytes());
            file.extend_from_slice(&(-h).to_le_bytes());
            file.extend_from_slice(&1u16.to_le_bytes());
            file.extend_from_slice(&32u16.to_le_bytes());
            file.extend_from_slice(&[0u8; 24]);
            file.extend_from_slice(&pixels);
            std::fs::write(path, file).map_err(|e| format!("{path}: {e}"))
        }
    }

    fn rect_json(r: Option<Rect>) -> String {
        r.map_or("null".into(), |r| format!("[{},{},{},{}]", r.x, r.y, r.w, r.h))
    }

    fn esc(s: &str) -> String {
        s.replace('\\', "\\\\").replace('"', "\\\"")
    }

    pub fn run() -> Result<(), String> {
        let a = args()?;
        // SAFETY: process-wide setting before any window exists.
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }.map_err(|e| e.to_string())?;
        let mut out = String::from("{");
        let scale_before = scale_now();
        let _ = write!(out, "\"scale_before\":\"{}\",", esc(&format!("{:?}", scale_before.as_ref().map(|s| SCALES.get(s.1 as usize)))));
        let mut restore_scale = None;
        if let Some(want) = a.scale {
            let index = SCALES.iter().position(|&s| s == want).ok_or("--scale: not a scale step")? as i32;
            let set = set_scale(index);
            if set.is_ok() {
                restore_scale = scale_before.as_ref().ok().map(|s| s.1);
                std::thread::sleep(Duration::from_secs(3));
            }
            let _ = write!(out, "\"scale_set\":\"{}\",", esc(&format!("{want}: {set:?}")));
        }
        let theme_before = light_theme();
        let result = shots(&a, &mut out);
        if let Some(v) = theme_before { let _ = set_light_theme(v); }
        if let Some(index) = restore_scale { let _ = set_scale(index); }
        let _ = write!(out, "\"theme_restored\":{},", light_theme() == theme_before);
        let _ = write!(out, "\"error\":{}}}", result.as_ref().err().map_or("null".into(), |e| format!("\"{}\"", esc(e))));
        std::fs::write(format!("{}/result.json", a.out), out).map_err(|e| e.to_string())?;
        result
    }

    fn shots(a: &Args, out: &mut String) -> Result<(), String> {
        // SAFETY: a plain popup window of this thread, destroyed at the end.
        let hwnd = unsafe {
            let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
            let class = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: instance.into(), lpszClassName: w!("WritePilotStripShot"), ..Default::default() };
            RegisterClassW(&class);
            let (w, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            let hwnd = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW, w!("WritePilotStripShot"), w!("WritePilot strip shot"),
                WS_POPUP | WS_VISIBLE, 0, 0, w, h, None, None, Some(instance.into()), None).map_err(|e| e.to_string())?;
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, w, h, SWP_SHOWWINDOW);
            DPI = GetDpiForWindow(hwnd);
            let _ = InvalidateRect(Some(hwnd), None, true);
            let _ = UpdateWindow(hwnd);
            hwnd
        };
        settle(800);
        // SAFETY: read after the window took its DPI.
        let dpi = unsafe { DPI };
        let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        let _ = write!(out, "\"dpi\":{dpi},\"screen\":[{w},{h}],\"line_px\":{},", line_px(dpi));
        let overlay = Overlay::start(Renderer::DComp).map_err(|e| format!("overlay start: {e:?}"))?;
        let _ = write!(out, "\"shots\":[");
        let mut first = true;
        for (si, scene) in SCENES.iter().enumerate() {
            let (places, speller) = strip_rows(scene);
            let hint = if scene.name == "notypo" { "а вчера?".to_string() } else { places[2].1.clone() };
            for (theme, light) in [("light", 1u32), ("dark", 0u32)] {
                set_light_theme(light)?;
                for (page, dark) in [("white", false), ("dark", true)] {
                    SCENE.store(si, Ordering::Relaxed);
                    DARK_PAGE.store(dark, Ordering::Relaxed);
                    // SAFETY: repaint of our own window.
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, true);
                        let _ = UpdateWindow(hwnd);
                    }
                    settle(300);
                    let (line, caret) = field_rects(hwnd, dpi, scene.typed);
                    let ink = page_colors(dark).1;
                    let color = Rgba::rgb((ink & 0xFF) as u8, ((ink >> 8) & 0xFF) as u8, ((ink >> 16) & 0xFF) as u8);
                    let field = Rect { x: 0, y: line.y - line.h / 2, w, h: line.h * 2 };
                    let request = Request {
                        field_id: 0,
                        text: hint.clone(),
                        caret: Some(caret),
                        field,
                        dpi,
                        font: Some(FieldFont { family: "Segoe UI".into(), size_pt: 11.0, weight: 400, italic: false, color: Some(color), guessed: false }),
                        placement: Placement::Inline,
                        line: Some(line),
                        line_before: Some((line, scene.typed.to_string())),
                        line_step: Some(layout(dpi).1),
                        pixel_fit: None,
                        free_lines_below: None,
                    };
                    let n = overlay.show(request);
                    let hint_frame = overlay.wait_frame(n, Duration::from_secs(5));
                    let selected = places.iter().position(|(l, _)| l == "2");
                    let n = overlay.show_list(ListRequest { rows: to_rows(&places), selected, emoji: false, strip: true, anchor: caret, dpi, at: None, ticket: 0 });
                    let list = overlay.wait_frame(n, Duration::from_secs(5));
                    settle(700);
                    let name = format!("strip-{}-{theme}-{page}.bmp", scene.name);
                    let taken = shot(&format!("{}/{name}", a.out));
                    let status = overlay.status();
                    let frame = overlay.frame();
                    if !first { out.push(','); }
                    first = false;
                    let texts: Vec<String> = places.iter().map(|(l, t)| format!("\"{l} {}\"", esc(t))).collect();
                    let items: Vec<String> = frame.list_items.iter().map(|r| rect_json(Some(*r))).collect();
                    let _ = write!(out, "{{\"file\":\"{name}\",\"scene\":\"{}\",\"theme\":\"{theme}\",\"page\":\"{page}\",\"places\":[{}],\"speller\":\"{}\",\"caret\":{},\"line\":{},\"hint\":\"{}\",\"hint_kind\":\"{}\",\"list\":\"{}\",\"panel\":{},\"window\":{},\"list_window\":{},\"list_panel\":{},\"list_items\":[{}],\"list_above\":{},\"renderer\":\"{:?}\",\"warp\":{},\"backdrop_unavailable\":{},\"shot\":\"{}\"}}",
                        scene.name, texts.join(","), esc(&format!("{speller:?}")), rect_json(Some(caret)), rect_json(Some(line)),
                        esc(&format!("{:?}", hint_frame.as_ref().map(|f| f.visible))), esc(&format!("{:?}", frame.kind)),
                        esc(&format!("{:?}", list.as_ref().map(|f| f.list_visible))),
                        rect_json(frame.panel), rect_json(frame.window), rect_json(frame.list_window), rect_json(frame.list_panel),
                        items.join(","), frame.list_above,
                        status.renderer, status.warp,
                        status.backdrop_unavailable.as_ref().map_or("null".into(), |b| format!("\"{}\"", esc(b))),
                        esc(&format!("{taken:?}")));
                    if scene.name == "notypo" && theme == "dark" && page == "dark" {
                        // the strip where the user dragged it, far from the caret
                        let at = Some((w / 2, h * 3 / 4));
                        let n = overlay.show_list(ListRequest { rows: to_rows(&places), selected, emoji: false, strip: true, anchor: caret, dpi, at, ticket: 0 });
                        let _ = overlay.wait_frame(n, Duration::from_secs(5));
                        settle(700);
                        let _ = shot(&format!("{}/strip-notypo-pinned.bmp", a.out));
                    }
                    let n = overlay.hide_at_once();
                    let _ = overlay.wait_frame(n, Duration::from_secs(5));
                    let n = overlay.hide_list();
                    let _ = overlay.wait_frame(n, Duration::from_secs(5));
                    settle(300);
                }
            }
        }
        let _ = write!(out, "],");
        if a.hold_ms > 0 { settle(a.hold_ms); }
        drop(overlay);
        // SAFETY: our own window.
        let _ = unsafe { DestroyWindow(hwnd) };
        Ok(())
    }
}
