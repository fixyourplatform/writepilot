//! The clipboard text and the marks password managers put on it, read in memory only.

use std::time::Duration;

use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::core::{PCWSTR, w};
use writepilot_core::screen::{ClipboardFlags, Mark};
use crate::clipboard_text::{MAX_CLIPBOARD_BYTES, decode_text};

/// `CF_UNICODETEXT`.
const CF_UNICODETEXT: u32 = 13;
/// Another program holds the clipboard open for a moment: try this many times with this pause.
const OPEN_TRIES: u32 = 10;
const OPEN_PAUSE: Duration = Duration::from_millis(15);

/// Closes the clipboard when dropped, so every way out of [`read_clipboard`] closes it.
struct Open;

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: the clipboard was opened by this thread when `Open` was made.
        let _ = unsafe { CloseClipboard() };
    }
}

fn format(name: PCWSTR) -> u32 {
    // SAFETY: `name` is a static NUL-terminated string.
    unsafe { RegisterClipboardFormatW(name) }
}

fn present(format: u32) -> bool {
    // SAFETY: plain query.
    format != 0 && unsafe { IsClipboardFormatAvailable(format) }.is_ok()
}

enum DataBound {
    Whole(usize),
    Prefix(usize),
}

/// Runs `f` on bounded locked memory; the clipboard must be open. Prefix reads
/// accommodate allocator padding in the registered DWORD marker formats.
fn with_data<T>(format: u32, bound: DataBound, f: impl FnOnce(&[u8]) -> T) -> Option<T> {
    // SAFETY: the clipboard is open (caller); the handle belongs to the clipboard and is not freed here.
    let handle: HANDLE = unsafe { GetClipboardData(format) }.ok()?;
    let global = HGLOBAL(handle.0);
    // SAFETY: `global` is the clipboard's memory object; it is unlocked below and the slice does not outlive the lock.
    unsafe {
        let size = GlobalSize(global);
        let size = match bound {
            DataBound::Whole(max) if size <= max => size,
            DataBound::Prefix(max) => size.min(max),
            _ => return None,
        };
        if size == 0 { return None; }
        let ptr = GlobalLock(global);
        if ptr.is_null() {
            return None;
        }
        let out = f(std::slice::from_raw_parts(ptr as *const u8, size));
        let _ = GlobalUnlock(global);
        Some(out)
    }
}

/// A mark known by its presence alone.
fn presence_mark(name: PCWSTR) -> Mark {
    let f = format(name);
    if f == 0 {
        Mark::NotRegistered
    } else if present(f) {
        Mark::Present(None)
    } else {
        Mark::Absent
    }
}

/// A DWORD mark with its value; `Present(None)` when the clipboard holds it but its data could not be read.
fn dword_mark(name: PCWSTR) -> Mark {
    let f = format(name);
    if f == 0 {
        return Mark::NotRegistered;
    }
    if !present(f) {
        return Mark::Absent;
    }
    let value = with_data(f, DataBound::Prefix(4), |b| b.get(..4).map(|v| u32::from_ne_bytes([v[0], v[1], v[2], v[3]])));
    Mark::Present(value.flatten())
}

/// The clipboard text with its marks ([`ClipboardFlags`]), or `None` when the clipboard cannot be opened or holds no
/// text (checked before the clipboard is opened). When a password manager marked the content, or a mark could not be read ([`ClipboardFlags::from_marks`]), the
/// text is not read at all: the string is empty and the flags tell why (`writepilot_core::screen::clipboard_context` then gives nothing). Nothing is kept or written.
pub fn read_clipboard() -> Option<(String, ClipboardFlags)> {
    // Without text the marks are useless; checked before opening so that a delayed-render owner (Snipping Tool) is
    // never asked to render its marks for an image.
    if !present(CF_UNICODETEXT) {
        return None;
    }
    let mut opened = false;
    for i in 0..OPEN_TRIES {
        // SAFETY: plain call; on success the clipboard is closed by `Open`.
        if unsafe { OpenClipboard(None) }.is_ok() {
            opened = true;
            break;
        }
        if i + 1 < OPEN_TRIES {
            std::thread::sleep(OPEN_PAUSE);
        }
    }
    if !opened {
        return None;
    }
    let _open = Open;
    if !present(CF_UNICODETEXT) {
        return None;
    }
    let flags = ClipboardFlags::from_marks(
        presence_mark(w!("ExcludeClipboardContentFromMonitorProcessing")),
        dword_mark(w!("CanIncludeInClipboardHistory")),
        dword_mark(w!("CanUploadToCloudClipboard")),
        presence_mark(w!("Clipboard Viewer Ignore")),
    );
    if flags.blocks() {
        return Some((String::new(), flags));
    }
    let text = with_data(CF_UNICODETEXT, DataBound::Whole(MAX_CLIPBOARD_BYTES), decode_text)??;
    Some((text, flags))
}
