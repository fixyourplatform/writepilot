//! Synthetic clipboard-only cases, refused outside the disposable Sandbox account.
//! cargo run -p writepilot-screen --example clipboard_context
#[cfg(not(windows))]
fn main() { std::process::exit(2); }
#[cfg(windows)]
fn main() {
    if std::env::var("USERNAME").ok().as_deref() != Some("WDAGUtilityAccount") {
        eprintln!("clipboard_context requires Windows Sandbox");
        std::process::exit(2);
    }
    let result = native::run();
    let passed = result.as_ref().is_ok_and(|cases| cases.iter().all(|(_, pass)| *pass));
    let cases = result.map(|cases| cases.into_iter().map(|(name, pass)| format!("\"{name}\":{pass}")).collect::<Vec<_>>().join(","))
        .unwrap_or_else(|_| "\"native_setup\":false".into());
    std::fs::write("result.json", format!("{{\"passed\":{passed},\"cases\":{{{cases}}},\"host_clipboard_access\":false}}\n")).unwrap();
    if !passed { std::process::exit(1); }
}
#[cfg(windows)]
mod native {
    use windows::{core::{Result, w}, Win32::{
        Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM},
        System::{DataExchange::*, Memory::*},
        UI::WindowsAndMessaging::*,
    }};
    struct Owner(HWND);
    impl Drop for Owner {
        fn drop(&mut self) { unsafe { let _ = OpenClipboard(Some(self.0)); let _ = EmptyClipboard(); let _ = CloseClipboard(); let _ = DestroyWindow(self.0); } }
    }
    static RENDERS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    unsafe extern "system" fn counting_owner(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if msg == WM_RENDERFORMAT { RENDERS.fetch_add(1, std::sync::atomic::Ordering::SeqCst); return LRESULT(0); }
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    }
    /// An image with delayed-render marks and no text, as Snipping Tool leaves it; the owner counts render requests.
    fn delayed_image(owner: HWND) -> Result<()> {
        unsafe { OpenClipboard(Some(owner))?; }
        let _open = Open;
        unsafe { EmptyClipboard()?; }
        for name in [w!("CanIncludeInClipboardHistory"), w!("CanUploadToCloudClipboard"), w!("PNG")] {
            let format = unsafe { RegisterClipboardFormatW(name) };
            if format == 0 { return Err(windows::core::Error::from_thread()); }
            // A NULL handle means delayed rendering; the call reports it as an error, so check availability instead.
            let _ = unsafe { SetClipboardData(format, None) };
            unsafe { IsClipboardFormatAvailable(format)?; }
        }
        Ok(())
    }
    struct Open;
    impl Drop for Open { fn drop(&mut self) { unsafe { let _ = CloseClipboard(); } } }
    fn set(format: u32, bytes: &[u8]) -> Result<()> {
        unsafe {
            let global = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
            let pointer = GlobalLock(global);
            if pointer.is_null() { let error = windows::core::Error::from_thread(); let _ = windows::Win32::Foundation::GlobalFree(Some(global)); return Err(error); }
            // Fill allocator padding too: malformed cases cannot acquire an accidental NUL.
            std::ptr::write_bytes(pointer as *mut u8, 0x41, GlobalSize(global));
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer as *mut u8, bytes.len());
            let _ = GlobalUnlock(global);
            if let Err(error) = SetClipboardData(format, Some(HANDLE(global.0))) {
                let _ = windows::Win32::Foundation::GlobalFree(Some(global)); return Err(error);
            }
        }
        Ok(())
    }
    fn replace(owner: HWND, text: &[u8], marker: Option<&[u8]>) -> Result<()> {
        unsafe { OpenClipboard(Some(owner))?; }
        let _open = Open;
        unsafe { EmptyClipboard()?; }
        set(13, text)?;
        if let Some(marker) = marker {
            let format = unsafe { RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")) };
            if format == 0 { return Err(windows::core::Error::from_thread()); }
            set(format, marker)?;
        }
        Ok(())
    }
    pub fn run() -> Result<Vec<(&'static str, bool)>> {
        let owner = Owner(unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("WritePilot synthetic clipboard"), WINDOW_STYLE(0), 0, 0, 1, 1, None, None, None, None)? });
        let text: Vec<u8> = "Synthetic ordinary clipboard text\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut cases = Vec::new();
        replace(owner.0, &text, None)?;
        cases.push(("ordinary_unicode", writepilot_screen::read_clipboard().is_some_and(|(s, _)| s == "Synthetic ordinary clipboard text")));
        replace(owner.0, &text, Some(&[0; 8]))?;
        cases.push(("padded_privacy_dword", writepilot_screen::read_clipboard().is_some_and(|(s, flags)| s.is_empty() && flags.no_history)));
        replace(owner.0, &text, Some(&[1, 0, 0, 0, 0, 0, 0, 0]))?;
        cases.push(("dword_one_is_not_a_private_marker", writepilot_screen::read_clipboard().is_some_and(|(s, flags)| !s.is_empty() && !flags.no_history)));
        replace(owner.0, &vec![0x41; 64 * 1024 + 2], None)?;
        cases.push(("oversized_allocation_refused", writepilot_screen::read_clipboard().is_none()));
        replace(owner.0, &[0x41; 32], None)?;
        // Windows normalizes CF_UNICODETEXT before consumers read it: the
        // actual Sandbox readback replaced the final UTF-16 unit with NUL.
        // Check that boundary explicitly instead of labelling valid normalized
        // data malformed. Raw unterminated input is covered by decoder unit tests.
        let normalized = unsafe {
            OpenClipboard(Some(owner.0))?;
            let _open = Open;
            let handle = GetClipboardData(13)?;
            let memory = windows::Win32::Foundation::HGLOBAL(handle.0);
            let size = GlobalSize(memory);
            let pointer = GlobalLock(memory);
            if pointer.is_null() { false } else {
                let bytes = std::slice::from_raw_parts(pointer as *const u8, size);
                let valid = size == 32 && bytes[..30].iter().all(|byte| *byte == 0x41)
                    && bytes[30..] == [0, 0];
                let _ = GlobalUnlock(memory);
                valid
            }
        };
        cases.push(("system_normalized_text_read_exactly", normalized && writepilot_screen::read_clipboard()
            .is_some_and(|(text, _)| text == "\u{4141}".repeat(15))));
        let class = WNDCLASSW { lpfnWndProc: Some(counting_owner), lpszClassName: w!("WritePilotDelayedOwner"), ..Default::default() };
        if unsafe { RegisterClassW(&class) } == 0 { return Err(windows::core::Error::from_thread()); }
        let delayed = Owner(unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("WritePilotDelayedOwner"), w!("WritePilot delayed owner"), WINDOW_STYLE(0), 0, 0, 1, 1, None, None, None, None)? });
        delayed_image(delayed.0)?;
        let none = writepilot_screen::read_clipboard().is_none();
        let asked = RENDERS.load(std::sync::atomic::Ordering::SeqCst);
        // Control: a direct request does reach the counter, so 0 above is not a counter that never counts.
        let control = unsafe {
            OpenClipboard(Some(owner.0))?;
            let _open = Open;
            let _ = GetClipboardData(RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")));
            RENDERS.load(std::sync::atomic::Ordering::SeqCst) > asked
        };
        cases.push(("image_with_delayed_marks_not_rendered", none && asked == 0 && control));
        Ok(cases)
    }
}
