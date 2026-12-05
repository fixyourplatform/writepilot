//! The Windows half of the screen and clipboard context. `writepilot_core::screen` decides what to capture,
//! which recognizer languages to use and what text goes into a request; this crate does the system calls:
//!
//! - [`window`], [`monitor_rect`], [`windows_above`]: the target window, its monitor and the windows above it, in
//!   physical screen pixels (the process must be Per-Monitor-V2 DPI aware);
//! - [`capture`]: the planned area of the screen into memory, enlarged and with the masks painted black — no file is
//!   ever written, not even a temporary one;
//! - [`Recognizer`]: `Windows.Media.Ocr` from that memory, lines back in screen coordinates, and
//!   [`Recognizer::snapshot`], the whole way from a window handle to the recognized lines;
//! - [`read_clipboard`]: the clipboard text with the marks password managers put on it, in memory only.
//!
//! On other systems the crate is empty, so the workspace builds everywhere.

#[cfg(windows)]
mod capture;
#[cfg(any(windows, test))]
mod capture_proof;
#[cfg(windows)]
mod clipboard;
#[cfg(any(windows, test))]
mod clipboard_text;
#[cfg(windows)]
mod ocr;
#[cfg(windows)]
mod win;

#[cfg(windows)]
pub use capture::{Frame, capture};
#[cfg(windows)]
pub use clipboard::read_clipboard;
#[cfg(windows)]
pub use ocr::{Reading, Recognizer, Snapshot, Timings};
#[cfg(windows)]
pub use win::{keyboard_languages, monitor_rect, per_monitor_v2, root_frame, set_thread_per_monitor_v2, window, windows_above};
