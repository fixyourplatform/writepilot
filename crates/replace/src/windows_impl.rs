use super::{
    Capture, Confirmation, Outcome, Refusal, PasteWaitAction, PASTE_FALLBACK_DELAY, PASTE_MAX_WAIT, PASTE_POLL_INTERVAL, char_to_utf16, fingerprint, native_selection_matches,
    should_reselect, restore_after_confirmation, resolve_replacement_error, paste_may_have_changed_text,
    sentence_or_line_bounds, utf16_to_char, wait_for_expected_or_stable,
    normalize_clipboard_newlines, should_restore_clipboard, ClipboardSession, ClipboardSnapshot,
    refused_paste, PasteResult, Restore, SourceState,
};
use std::{ffi::{OsString, c_void}, os::windows::ffi::OsStringExt, sync::{LazyLock, Mutex}, time::{Duration, Instant}};
use windows::core::{BSTR, Interface, w};
use windows::Win32::{
    Foundation::{CloseHandle, E_FAIL, ERROR_SUCCESS, GetLastError, GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, SetLastError, WPARAM},
    Graphics::Gdi::{CopyEnhMetaFileW, CopyMetaFileW, DeleteEnhMetaFile, DeleteMetaFile, DeleteObject,
        HBITMAP, HENHMETAFILE, HGDIOBJ, HMETAFILE, HPALETTE},
    Security::{TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel},
    System::{
        DataExchange::{CloseClipboard, EmptyClipboard, EnumClipboardFormats, GetClipboardData, GetClipboardOwner, GetClipboardSequenceNumber, METAFILEPICT, OpenClipboard, RegisterClipboardFormatW, SetClipboardData},
        Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE},
        Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        Ole::{CLIPBOARD_FORMAT, OleDuplicateData, SafeArrayDestroy, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound},
        Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        },
        Variant::{InitVariantFromInt32Array, VariantClear},
    },
    UI::{
        Accessibility::{
            CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationElement,
            IUIAutomationTextPattern, IUIAutomationTextRange, TreeScope_Subtree, UIA_RuntimeIdPropertyId,
            TextPatternRangeEndpoint_End,
            TextPatternRangeEndpoint_Start, TextUnit_Character, UIA_TextPatternId,
        },
        WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GUITHREADINFO, GetClassNameW, GetForegroundWindow, GetGUIThreadInfo,
            GetWindowThreadProcessId, SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW,
            WINDOW_EX_STYLE, WS_POPUP,
        },
    },
};

const MAX_DOCUMENT_UTF16: i32 = 200_000;
const EM_SETSEL_VALUE: u32 = 0x00B1;
const EM_REPLACESEL_VALUE: u32 = 0x00C2;
const TIMEOUT_MS: u32 = 500;
const CF_UNICODETEXT_VALUE: u32 = 13;

type ClipboardFormats = Vec<(u32, OwnedClipboardData)>;
type SavedClipboard = ClipboardSnapshot<ClipboardFormats>;

// Serialize WritePilot clipboard transactions through their last readback. The separate session
// lock lets shutdown restore a published word while the acceptance worker is still in UIA.
static CLIPBOARD_TRANSACTION: Mutex<()> = Mutex::new(());
static ACCEPTANCE_CLIPBOARD: LazyLock<Mutex<ClipboardSession<ClipboardFormats>>> =
    LazyLock::new(|| Mutex::new(ClipboardSession::default()));

#[derive(Clone, Copy)]
enum ClipboardKind { Memory, Bitmap, Palette, Metafile, EnhancedMetafile }

impl ClipboardKind {
    fn for_format(format: u32) -> windows::core::Result<Self> {
        match format {
            2 | 130 => Ok(Self::Bitmap), // CF_BITMAP / CF_DSPBITMAP
            9 => Ok(Self::Palette),
            3 | 131 => Ok(Self::Metafile), // METAFILEPICT contains a nested HMETAFILE
            14 | 142 => Ok(Self::EnhancedMetafile),
            1 | 4..=8 | 10..=13 | 15..=17 | 129 | 0xc000..=0xffff => Ok(Self::Memory),
            // CF_GDIOBJFIRST..LAST is HGLOBAL but requires owner-managed cleanup. Our
            // temporary window cannot inherit that lifetime; refuse before EmptyClipboard.
            // Private formats and CF_OWNERDISPLAY may depend on arbitrary owner resources.
            // Unknown formats must not be guessed to be HGLOBAL or silently discarded.
            _ => Err(windows::core::Error::new(E_FAIL, format!("clipboard format {format} cannot be safely restored"))),
        }
    }

    fn duplicate(self, source: HANDLE, format: u32) -> windows::core::Result<OwnedClipboardData> {
        let failed = || windows::core::Error::new(E_FAIL, format!("could not duplicate clipboard format {format}"));
        unsafe {
            match self {
                Self::EnhancedMetafile => {
                    let copy = CopyEnhMetaFileW(HENHMETAFILE(source.0), windows::core::PCWSTR::null());
                    if copy.is_invalid() { return Err(failed()); }
                    Ok(OwnedClipboardData::EnhancedMetafile(copy))
                }
                Self::Metafile => {
                    // Only this format's container is HGLOBAL. Clone the nested GDI object
                    // separately so every failure after allocation already has a typed owner.
                    let memory = HGLOBAL(source.0);
                    if GlobalSize(memory) < std::mem::size_of::<METAFILEPICT>() { return Err(failed()); }
                    let ptr = GlobalLock(memory).cast::<METAFILEPICT>();
                    if ptr.is_null() { return Err(failed()); }
                    let picture = ptr.read();
                    let _ = GlobalUnlock(memory);
                    let metafile = CopyMetaFileW(picture.hMF, windows::core::PCWSTR::null());
                    if metafile.is_invalid() { return Err(failed()); }
                    let mut copy = OwnedClipboardData::Metafile { memory: HGLOBAL::default(), metafile };
                    let allocation = GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of::<METAFILEPICT>())
                        .map_err(|error| clipboard_error("GlobalAlloc METAFILEPICT", error))?;
                    if let OwnedClipboardData::Metafile { memory, .. } = &mut copy { *memory = allocation; }
                    let ptr = GlobalLock(allocation).cast::<METAFILEPICT>();
                    if ptr.is_null() { return Err(failed()); }
                    ptr.write(METAFILEPICT { hMF: metafile, ..picture });
                    let _ = GlobalUnlock(allocation);
                    Ok(copy)
                }
                Self::Memory | Self::Bitmap | Self::Palette => {
                    // OLE handles bitmap/palette as GDI objects. Display formats use the same
                    // underlying type but must be mapped to the corresponding base format.
                    let base = match self { Self::Bitmap => 2, Self::Palette => 9, _ => format as u16 };
                    let copy = OleDuplicateData(source, CLIPBOARD_FORMAT(base), GMEM_MOVEABLE);
                    if copy.is_invalid() { return Err(failed()); }
                    Ok(match self {
                        Self::Bitmap => OwnedClipboardData::Bitmap(HBITMAP(copy.0)),
                        Self::Palette => OwnedClipboardData::Palette(HPALETTE(copy.0)),
                        _ => OwnedClipboardData::Memory(HGLOBAL(copy.0)),
                    })
                }
            }
        }
    }
}

enum OwnedClipboardData {
    Memory(HGLOBAL),
    Bitmap(HBITMAP),
    Palette(HPALETTE),
    Metafile { memory: HGLOBAL, metafile: HMETAFILE },
    EnhancedMetafile(HENHMETAFILE),
}

// SAFETY: these are uniquely owned, independently duplicated, unlocked memory/GDI objects.
// No window, HDC, borrowed clipboard handle, or apartment-bound interface travels with them.
// The snapshot moves between workers; no handle is accessed concurrently on both threads.
unsafe impl Send for OwnedClipboardData {}

impl OwnedClipboardData {
    fn handle(&self) -> HANDLE {
        match self {
            Self::Memory(handle) => HANDLE(handle.0),
            Self::Bitmap(handle) => HANDLE(handle.0),
            Self::Palette(handle) => HANDLE(handle.0),
            Self::Metafile { memory, .. } => HANDLE(memory.0),
            Self::EnhancedMetafile(handle) => HANDLE(handle.0),
        }
    }

    fn publish(&mut self, format: u32) -> windows::core::Result<()> {
        unsafe { SetClipboardData(format, Some(self.handle())) }
            .map_err(|error| clipboard_error("SetClipboardData saved format", error))?;
        // Only success transfers ownership to Windows, including a metafile's nested handle.
        match self {
            Self::Memory(handle) => *handle = HGLOBAL::default(),
            Self::Bitmap(handle) => *handle = HBITMAP::default(),
            Self::Palette(handle) => *handle = HPALETTE::default(),
            Self::Metafile { memory, metafile } => { *memory = HGLOBAL::default(); *metafile = HMETAFILE::default(); }
            Self::EnhancedMetafile(handle) => *handle = HENHMETAFILE::default(),
        }
        Ok(())
    }
}

impl Drop for OwnedClipboardData {
    fn drop(&mut self) {
        unsafe {
            match self {
                Self::Memory(handle) if !handle.is_invalid() => { let _ = GlobalFree(Some(*handle)); }
                Self::Bitmap(handle) if !handle.is_invalid() => { let _ = DeleteObject(HGDIOBJ(handle.0)); }
                Self::Palette(handle) if !handle.is_invalid() => { let _ = DeleteObject(HGDIOBJ(handle.0)); }
                Self::Metafile { memory, metafile } => {
                    if !metafile.is_invalid() { let _ = DeleteMetaFile(*metafile); }
                    if !memory.is_invalid() { let _ = GlobalFree(Some(*memory)); }
                }
                Self::EnhancedMetafile(handle) if !handle.is_invalid() => { let _ = DeleteEnhMetaFile(Some(*handle)); }
                _ => {}
            }
        }
    }
}

/// Owns the window and the open clipboard on this thread. A real owner follows the documented
/// API contract and lets us distinguish our published sequence from another application's copy.
struct OpenClipboardOwner { hwnd: HWND, opened: bool }

fn clipboard_error(operation: &str, error: windows::core::Error) -> windows::core::Error {
    windows::core::Error::new(error.code(), format!("{operation}: {error}"))
}

impl OpenClipboardOwner {
    fn open() -> windows::core::Result<Self> {
        // SAFETY: a hidden system-class window created and destroyed on this thread. No message
        // loop is needed: all clipboard formats are materialized, never delay-rendered.
        let hwnd = unsafe {
            CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WS_POPUP,
                0, 0, 0, 0, None, None, None, None)
        }.map_err(|error| clipboard_error("CreateWindowExW clipboard owner", error))?;
        let mut owner = Self { hwnd, opened: false };
        for attempt in 0..5 {
            match unsafe { OpenClipboard(Some(owner.hwnd)) } {
                Ok(()) => {
                    owner.opened = true;
                    return Ok(owner);
                }
                Err(error) if attempt == 4 => return Err(clipboard_error("OpenClipboard", error)),
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        unreachable!("the final OpenClipboard attempt returns")
    }

    fn close(mut self) -> windows::core::Result<()> {
        self.close_keep_owner()
    }

    fn close_keep_owner(&mut self) -> windows::core::Result<()> {
        let result = unsafe { CloseClipboard() }.map_err(|error| clipboard_error("CloseClipboard", error));
        if result.is_ok() {
            self.opened = false;
        }
        result
    }

    fn published_sequence(&self) -> windows::core::Result<u32> {
        debug_assert!(!self.opened);
        // Closing can add synthesized text formats and advance the sequence. Read it after
        // CloseClipboard, then validate ownership, in this order: a copy between close and the
        // sequence read must not make us save another application's sequence as our own.
        let sequence = unsafe { GetClipboardSequenceNumber() };
        if sequence != 0 && unsafe { GetClipboardOwner() }.is_ok_and(|owner| owner == self.hwnd) {
            Ok(sequence)
        } else {
            Err(windows::core::Error::new(E_FAIL, "clipboard ownership changed after publication or its sequence is unavailable"))
        }
    }
}

impl Drop for OpenClipboardOwner {
    fn drop(&mut self) {
        // SAFETY: ownership never leaves the creating thread; close before destroying its window.
        unsafe {
            if self.opened { let _ = CloseClipboard(); }
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn replace_clipboard(text: &str) -> windows::core::Result<SavedClipboard> {
    drain_acceptance_clipboard()?;
    super::native_stage(super::NativeEditStage::Clipboard);
    let mut owner = OpenClipboardOwner::open()?;
    let mut formats = snapshot_open_clipboard(|| Ok(()))?;
    let sequence = install_open_clipboard(&mut owner, &mut formats, text)?;
    Ok(SavedClipboard { sequence, formats })
}

fn snapshot_open_clipboard(
    check: impl Fn() -> windows::core::Result<()>,
) -> windows::core::Result<ClipboardFormats> {
    let mut saved = Vec::new();
    let mut format = 0u32;
    loop {
        unsafe { SetLastError(ERROR_SUCCESS); }
        format = unsafe { EnumClipboardFormats(format) };
        if format == 0 {
            if unsafe { GetLastError() } != ERROR_SUCCESS {
                return Err(clipboard_error("EnumClipboardFormats", windows::core::Error::from_thread()));
            }
            break;
        }
        let kind = ClipboardKind::for_format(format)?;
        let handle = unsafe { GetClipboardData(format) }
            .map_err(|error| clipboard_error("GetClipboardData for snapshot", error))?;
        check()?; // delayed-render clipboard providers may block GetClipboardData
        saved.push((format, kind.duplicate(handle, format)?));
    }
    Ok(saved)
}

fn install_open_clipboard(
    owner: &mut OpenClipboardOwner,
    saved: &mut ClipboardFormats,
    text: &str,
) -> windows::core::Result<u32> {
    let mut emptied = false;
    let installed = (|| {
        unsafe { EmptyClipboard() }.map_err(|error| clipboard_error("EmptyClipboard", error))?;
        emptied = true;
        set_clipboard_data(CF_UNICODETEXT_VALUE, &wide_clipboard(text))?;
        for (name, bytes) in [
            ("ExcludeClipboardContentFromMonitorProcessing", vec![0]),
            ("CanIncludeInClipboardHistory", 0u32.to_le_bytes().to_vec()),
            ("CanUploadToCloudClipboard", 0u32.to_le_bytes().to_vec()),
        ] {
            let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
            let registered = unsafe { RegisterClipboardFormatW(windows::core::PCWSTR(wide.as_ptr())) };
            if registered == 0 {
                return Err(clipboard_error("RegisterClipboardFormatW privacy flag", windows::core::Error::from_thread()));
            }
            set_clipboard_data(registered, &bytes)?;
        }
        owner.close_keep_owner()?;
        Ok::<(), windows::core::Error>(())
    })();
    if let Err(error) = installed {
        // All original formats already have independent resources. Roll back only after an
        // actual mutation and only if EmptyClipboard succeeds while we still own the lock.
        if emptied && owner.opened && unsafe { EmptyClipboard() }.is_ok() {
            for (format, data) in saved { let _ = data.publish(*format); }
        }
        return Err(error);
    }
    owner.published_sequence()
}

fn wide_clipboard(text: &str) -> Vec<u8> {
    normalize_clipboard_newlines(text).encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

fn set_clipboard_data(format: u32, bytes: &[u8]) -> windows::core::Result<()> {
    let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }
        .map_err(|error| clipboard_error("GlobalAlloc clipboard data", error))?;
    let ptr = unsafe { GlobalLock(memory) };
    if ptr.is_null() {
        let error = windows::core::Error::from_thread();
        let _ = unsafe { GlobalFree(Some(memory)) };
        return Err(clipboard_error("GlobalLock clipboard data", error));
    }
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len()); GlobalUnlock(memory); }
    if let Err(error) = unsafe { SetClipboardData(format, Some(HANDLE(memory.0))) } {
        let _ = unsafe { GlobalFree(Some(memory)) };
        return Err(clipboard_error("SetClipboardData", error));
    }
    Ok(())
}

fn restore_clipboard(mut saved: SavedClipboard) {
    let _ = restore_saved_clipboard(&mut saved);
}

fn restore_saved_clipboard(saved: &mut SavedClipboard) -> windows::core::Result<()> {
    super::native_stage(super::NativeEditStage::RestoreClipboard);
    if !should_restore_clipboard(unsafe { GetClipboardSequenceNumber() }, saved.sequence) {
        return Ok(());
    }
    let owner = OpenClipboardOwner::open()?;
    let restored = restore_clipboard_while_open(saved, &owner);
    let _ = owner.close();
    restored
}

fn restore_clipboard_while_open(
    saved: &mut SavedClipboard,
    _owner: &OpenClipboardOwner,
) -> windows::core::Result<()> {
    // A different application may have copied while OpenClipboard was retrying.
    if !should_restore_clipboard(unsafe { GetClipboardSequenceNumber() }, saved.sequence) {
        return Ok(());
    }
    unsafe { EmptyClipboard() }?;
    for (format, data) in &mut saved.formats { let _ = data.publish(*format); }
    for (name, bytes) in [
        ("ExcludeClipboardContentFromMonitorProcessing", vec![0]),
        ("CanIncludeInClipboardHistory", 0u32.to_le_bytes().to_vec()),
        ("CanUploadToCloudClipboard", 0u32.to_le_bytes().to_vec()),
    ] {
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let registered = unsafe { RegisterClipboardFormatW(windows::core::PCWSTR(wide.as_ptr())) };
        if registered != 0 { let _ = set_clipboard_data(registered, &bytes); }
    }
    Ok(())
}

/// Deadline of the last confirmed paste. An in-flight paste has no idle deadline yet.
pub fn acceptance_clipboard_deadline() -> Option<Instant> {
    ACCEPTANCE_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()).deadline()
}

pub fn restore_due_acceptance_clipboard() {
    let mut session = ACCEPTANCE_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
    let _ = session.restore_due(Instant::now(), restore_saved_clipboard);
}

/// Also used after cancelling the worker. Never wait for the target's UIA readback, but
/// give an in-flight paste its quiet period before returning the clipboard.
pub fn finish_acceptance_clipboard() {
    let _ = drain_acceptance_clipboard();
}

fn drain_acceptance_clipboard() -> windows::core::Result<()> {
    let mut session = ACCEPTANCE_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
    let quiet = session.remaining_quiet(Instant::now());
    if !quiet.is_zero() {
        std::thread::sleep(quiet);
    }
    session.restore(restore_saved_clipboard)
}

fn prepare_acceptance_clipboard(
    text: &str,
    permitted: impl Fn() -> bool,
) -> windows::core::Result<(u32, bool)> {
    super::native_stage(super::NativeEditStage::Clipboard);
    let check = || {
        if permitted() {
            Ok(())
        } else {
            Err(windows::core::Error::new(E_FAIL, "acceptance cancelled before clipboard mutation"))
        }
    };
    check()?;
    let mut session = ACCEPTANCE_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
    let mut owner = OpenClipboardOwner::open()?;
    check()?;
    let original = session.take_for_paste(unsafe { GetClipboardSequenceNumber() });
    let reused_sequence = original.as_ref().map(|saved| saved.sequence);
    let mut formats = match original {
        Some(saved) => saved.formats,
        None => {
            // Delayed rendering may block GetClipboardData. The session is empty, so
            // shutdown can proceed and the closing check will reject a cancelled install.
            drop(session);
            let formats = snapshot_open_clipboard(check)?;
            session = ACCEPTANCE_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
            check()?;
            formats
        }
    };
    let sequence = match install_open_clipboard(&mut owner, &mut formats, text) {
        Ok(sequence) => sequence,
        Err(error) => {
            if let Some(sequence) = reused_sequence {
                // The refusal path restores this only if the previous word is still installed.
                // After a partial install the rollback ran under the original clipboard lock.
                session.publish(sequence, formats);
            }
            return Err(error);
        }
    };
    session.publish(sequence, formats);
    Ok((sequence, reused_sequence.is_some()))
}

fn finish_acceptance_paste(pid: u32, reused: bool, result: PasteResult) {
    let mut session = ACCEPTANCE_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
    match session.finish(pid, reused, result, Instant::now()) {
        Restore::Deferred => return,
        Restore::AfterQuiet => std::thread::sleep(super::CONFIRM_QUIET_PERIOD),
        Restore::Now => {}
    }
    let _ = session.restore(restore_saved_clipboard);
}

fn restore_after_acceptance_refusal(pid: u32, context_changed: bool) {
    let mut session = ACCEPTANCE_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
    let mut still_published = false;
    let _ = session.restore(|saved| {
        super::native_stage(super::NativeEditStage::RestoreClipboard);
        if !should_restore_clipboard(unsafe { GetClipboardSequenceNumber() }, saved.sequence) {
            return Ok(());
        }
        let owner = OpenClipboardOwner::open()?;
        still_published = should_restore_clipboard(unsafe { GetClipboardSequenceNumber() }, saved.sequence);
        let restored = restore_clipboard_while_open(saved, &owner);
        let _ = owner.close();
        restored
    });
    session.finish(pid, still_published, PasteResult::Refused { context_changed }, Instant::now());
}

/// Explicit Copy from the Rewrite window. Preserve the variant verbatim, including its newlines;
/// unlike temporary paste data this is meant to remain in the user's clipboard.
pub fn copy_text(text: &str) -> windows::core::Result<()> {
    let _transaction = CLIPBOARD_TRANSACTION.lock().unwrap_or_else(|e| e.into_inner());
    drain_acceptance_clipboard()?;
    let bytes: Vec<u8> = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    let owner = OpenClipboardOwner::open()?;
    unsafe { EmptyClipboard() }?;
    set_clipboard_data(CF_UNICODETEXT_VALUE, &bytes)?;
    owner.close()
}

struct Snapshot {
    target: writepilot_field::Target,
    selected: String,
    before: String,
    after: String,
    document: String,
    start_utf16: usize,
    end_utf16: usize,
    multiline: bool,
    document_range: IUIAutomationTextRange,
    range: IUIAutomationTextRange,
}

pub fn capture(target: &writepilot_field::Target, deadline: Instant) -> Result<Capture, Refusal> {
    super::native_stage(super::NativeEditStage::Capture);
    let target = target.clone();
    run_mta(move || capture_on_mta(&target, deadline))
}

fn capture_on_mta(target: &writepilot_field::Target, deadline: Instant) -> Result<Capture, Refusal> {
    let original = read_snapshot(target)?;
    if !original.selected.is_empty() {
        return Ok(as_capture(&original));
    }
    if !is_collapsed(&original.range)? {
        return Err(Refusal::FieldUnavailable("the editor did not return a collapsed caret".into()));
    }
    let caret = original.start_utf16;
    let caret_char = utf16_to_char(&original.document, caret).ok_or_else(|| {
        Refusal::FieldUnavailable("caret falls inside a UTF-16 surrogate pair".into())
    })?;
    let (start_char, end_char) = sentence_or_line_bounds(&original.document, caret_char)
        .filter(|(start, end)| start < end)
        .ok_or_else(|| Refusal::FieldUnavailable("could not determine a sentence or line".into()))?;
    let start = char_to_utf16(&original.document, start_char).unwrap_or(0);
    let end = char_to_utf16(&original.document, end_char).unwrap_or(start);
    let range = unsafe { original.document_range.Clone() }.map_err(uia_unavailable)?;
    move_range(&range, start, end, original.document.encode_utf16().count())?;
    let expected = read_range_snapshot(target, original.document_range, original.document.clone(), range)?;
    if (expected.start_utf16, expected.end_utf16) != (start, end) {
        return Err(Refusal::FieldUnavailable("provider could not locate the rewrite range".into()));
    }
    // Verify that this provider can reconstruct the original caret before
    // publishing a selection that the user may later want to dismiss.
    caret_range(&expected, caret)?;
    let mut capture = as_capture(&expected);
    capture.original_caret_utf16 = Some(caret);
    let current = read_snapshot(target)?;
    if current.document != original.document
        || (current.start_utf16, current.end_utf16) != (caret, caret)
        || !is_collapsed(&current.range)?
    {
        return Err(Refusal::TargetChanged("the document or caret changed during capture".into()));
    }
    if Instant::now() >= deadline {
        return Err(Refusal::FieldUnavailable("capture timed out before selecting the rewrite range".into()));
    }
    if unsafe { GetForegroundWindow() }.0 as isize != target.foreground {
        return Err(Refusal::TargetChanged("focus changed during capture".into()));
    }
    let result = unsafe { expected.range.Select() }.map_err(uia_unavailable).and_then(|()| {
        wait_for_ui_selection(&original.document, (caret, caret), (start, end), || read_snapshot(target))
    });
    if let Err(reason) = result {
        // Select may have reached the provider even if the capture cannot open Rewrite.
        let _ = restore_caret_on_mta(&capture, None);
        return Err(reason);
    }
    Ok(capture)
}

pub fn restore_caret(capture: &Capture, deadline: Option<Instant>) -> Result<(), Refusal> {
    if capture.original_caret_utf16.is_none() {
        return Ok(());
    }
    run_mta(|| restore_caret_on_mta(capture, deadline))
}

fn restore_caret_on_mta(capture: &Capture, deadline: Option<Instant>) -> Result<(), Refusal> {
    let automation = automation()?;
    let target = &capture.target;
    let element = focused_element(&automation, target)
        .or_else(|_| source_element(&automation, target))?;
    let read = || read_element_snapshot(&element, target, false);
    let current = read()?;
    let Some(caret) = capture.caret_to_restore(&as_capture(&current)) else {
        return Ok(());
    };
    let range = caret_range(&current, caret)?;
    // Preparing the caret calls into the provider. Recheck the live selection
    // and document afterwards before issuing the single selection change.
    if capture.caret_to_restore(&as_capture(&read()?)) != Some(caret)
        || deadline.is_some_and(|limit| Instant::now() >= limit)
    {
        return Ok(());
    }
    unsafe { range.Select() }.map_err(uia_unavailable)?;
    wait_for_ui_selection(&current.document, (current.start_utf16, current.end_utf16), (caret, caret), read)
}

fn source_element(
    automation: &IUIAutomation,
    target: &writepilot_field::Target,
) -> Result<IUIAutomationElement, Refusal> {
    let foreground = HWND(target.foreground as *mut _);
    let focus = HWND(target.focus as *mut _);
    let changed = || Refusal::TargetChanged("the original editor is no longer available".into());
    if target.element_id.is_empty() || target.pid == 0
        || window_pid(focus) != target.pid
        || writepilot_hook::element_window_relation(target.foreground, target.focus)
            == writepilot_hook::ElementWindowRelation::Different
    {
        return Err(changed());
    }
    // Resolve the full RuntimeId inside the original window without activating it.
    let root = unsafe { automation.ElementFromHandle(foreground) }.map_err(uia_unavailable)?;
    let mut id = unsafe { InitVariantFromInt32Array(&target.element_id) }.map_err(uia_unavailable)?;
    let condition = unsafe { automation.CreatePropertyCondition(UIA_RuntimeIdPropertyId, &id) };
    unsafe { VariantClear(&mut id) }.map_err(uia_unavailable)?;
    let element = unsafe { root.FindFirst(TreeScope_Subtree, &condition.map_err(uia_unavailable)?) }
        .map_err(uia_unavailable)?;
    let runtime_id = unsafe { element.GetRuntimeId() }.map_err(uia_unavailable)?;
    let element_hwnd = unsafe { element.CurrentNativeWindowHandle() }.map_err(uia_unavailable)?;
    if unsafe { copy_runtime_id(runtime_id) }.map_err(Refusal::FieldUnavailable)? != target.element_id
        || !writepilot_hook::element_process_matches(
            target.pid, window_pid(focus), unsafe { element.CurrentProcessId() }.map_err(uia_unavailable)?,
        )
        || writepilot_hook::element_window_relation(element_hwnd.0 as isize, target.focus)
            == writepilot_hook::ElementWindowRelation::Different
    {
        return Err(changed());
    }
    Ok(element)
}

fn caret_range(current: &Snapshot, caret: usize) -> Result<IUIAutomationTextRange, Refusal> {
    let unavailable = || Refusal::FieldUnavailable("provider could not locate the original caret".into());
    let caret_char = utf16_to_char(&current.document, caret).ok_or_else(unavailable)?;
    let byte = current.document.char_indices().nth(caret_char)
        .map_or(current.document.len(), |(offset, _)| offset);
    let prefix = &current.document[..byte];
    let (source, endpoint) = match caret {
        offset if offset == current.start_utf16 => (current.range.clone(), TextPatternRangeEndpoint_Start),
        offset if offset == current.end_utf16 => (current.range.clone(), TextPatternRangeEndpoint_End),
        0 => (current.document_range.clone(), TextPatternRangeEndpoint_Start),
        _ if byte == current.document.len() => (current.document_range.clone(), TextPatternRangeEndpoint_End),
        _ => {
            // An exact prefix works even if the provider counts CRLF or surrogate
            // pairs differently in its implementation of TextUnit_Character.
            let found = unsafe { current.document_range.FindText(&BSTR::from(prefix), false, false) }
                .map_err(uia_unavailable)?;
            (found, TextPatternRangeEndpoint_End)
        }
    };
    let range = unsafe { source.Clone() }.map_err(uia_unavailable)?;
    let other = if endpoint == TextPatternRangeEndpoint_Start {
        TextPatternRangeEndpoint_End
    } else {
        TextPatternRangeEndpoint_Start
    };
    unsafe { range.MoveEndpointByRange(other, &source, endpoint) }.map_err(uia_unavailable)?;
    let before = unsafe { current.document_range.Clone() }.map_err(uia_unavailable)?;
    unsafe { before.MoveEndpointByRange(TextPatternRangeEndpoint_End, &range, TextPatternRangeEndpoint_Start) }
        .map_err(uia_unavailable)?;
    if !is_collapsed(&range)?
        || unsafe { before.GetText(MAX_DOCUMENT_UTF16) }.map_err(uia_unavailable)?.to_string() != prefix
    {
        return Err(unavailable());
    }
    Ok(range)
}

fn is_collapsed(range: &IUIAutomationTextRange) -> Result<bool, Refusal> {
    unsafe { range.CompareEndpoints(TextPatternRangeEndpoint_Start, range, TextPatternRangeEndpoint_End) }
        .map(|order| order == 0)
        .map_err(uia_unavailable)
}

fn wait_for_ui_selection(
    document: &str,
    initial: (usize, usize),
    expected: (usize, usize),
    mut read: impl FnMut() -> Result<Snapshot, Refusal>,
) -> Result<(), Refusal> {
    // A renderer can publish Select asynchronously. Wait only while the previous
    // selection is still visible and never repeat Select.
    let deadline = Instant::now() + Duration::from_millis(200);
    super::wait_for_selection(|| {
        let current = read()?;
        Ok(super::selection_readback_ready(
            document, initial, expected, &current.document, (current.start_utf16, current.end_utf16),
        )?.then_some(()))
    }, || {
        if Instant::now() >= deadline { return false; }
        std::thread::sleep(Duration::from_millis(10));
        Instant::now() < deadline
    })
}

fn uia_unavailable(error: windows::core::Error) -> Refusal {
    Refusal::FieldUnavailable(error.to_string())
}

pub fn replace(capture: &Capture, new_text: &str, hook: &writepilot_hook::Hook) -> Outcome {
    super::native_stage(super::NativeEditStage::Rewrite);
    if new_text.encode_utf16().count() > MAX_DOCUMENT_UTF16 as usize {
        return Outcome::Refused(Refusal::UnsupportedReplacement(
            "replacement exceeds the supported text limit".into(),
        ));
    }
    let _transaction = CLIPBOARD_TRANSACTION.lock().unwrap_or_else(|e| e.into_inner());
    let mut mutation_attempted = false;
    let result = run_mta(|| replace_on_mta(capture, new_text, hook, &mut mutation_attempted));
    match result {
        Ok((wait_for_input, saved)) => {
            let confirmation = confirm_after_replace(capture, new_text, wait_for_input);
            let confirmed = restore_after_confirmation(&confirmation);
            let variant_left_in_clipboard = saved.is_some() && !confirmed;
            if confirmed {
                if let Some(saved) = saved { restore_clipboard(saved); }
            }
            match confirmation {
                Confirmation::Replaced => Outcome::Replaced(Confirmation::Replaced),
                other @ Confirmation::PartiallyReplaced { .. } => Outcome::NotConfirmed(other),
                Confirmation::NotReplaced { reason, .. } => Outcome::NotConfirmed(Confirmation::NotReplaced { reason, variant_left_in_clipboard }),
            }
        }
        Err(reason) => resolve_replacement_error(reason, mutation_attempted, || {
            confirm_after_replace(capture, new_text, false)
        }),
    }
}

pub fn confirm(capture: &Capture, new_text: &str) -> Confirmation {
    confirm_after_replace(capture, new_text, false)
}

/// Paste text into the supplied target. A confirmed paste can leave the original clipboard
/// in the process-wide acceptance session for the worker to restore when idle.
/// The completion worker owns this entire operation. Unlike Rewrite's legacy API,
/// every mutation goes through the exact hook lease and reports its mutation risk.
pub fn accept_text(text: &str, expected_before: &str, expected_after: &str, target: &writepilot_field::Target, hook: &writepilot_hook::Hook,
    lease: writepilot_hook::AcceptLease, cancel: &writepilot_hook::AcceptCancellation) -> writepilot_hook::AcceptOutcome {
    let _transaction = CLIPBOARD_TRANSACTION.lock().unwrap_or_else(|e| e.into_inner());
    accept_text_inner(text,expected_before,expected_after,target,hook,lease,cancel,false)
}

/// The retained native tail is part of the exact acceptance context. The same
/// lease, target preflight, final unchanged-context check and hook-thread commit
/// remain authoritative; acceptance inserts at the caret before that tail.
pub(super) fn accept_reserved_text(text:&str,before:&str,tail:&str,target:&writepilot_field::Target,hook:&writepilot_hook::Hook,
    lease:writepilot_hook::AcceptLease,cancel:&writepilot_hook::AcceptCancellation)->writepilot_hook::AcceptOutcome {
    accept_text_inner(text,before,tail,target,hook,lease,cancel,true)
}

fn accept_text_inner(text: &str, expected_before: &str, expected_after: &str, target: &writepilot_field::Target, hook: &writepilot_hook::Hook,
    lease: writepilot_hook::AcceptLease, cancel: &writepilot_hook::AcceptCancellation,reserved:bool) -> writepilot_hook::AcceptOutcome {
    use writepilot_hook::{AcceptInput, AcceptOutcome, InputError, MutationRisk};
    super::native_stage(super::NativeEditStage::AcceptancePreflight);
    let target_hook = writepilot_hook::Target { foreground: target.foreground, focus: target.focus,
        pid: target.pid, element_id: target.element_id.clone() };
    let refuse = |error, context_changed| {
        if !reserved {
            restore_after_acceptance_refusal(target.pid, context_changed);
        }
        AcceptOutcome::refused(error)
    };
    if let Err(error) = hook.preflight_accept(&target_hook, lease, cancel) {
        return refuse(error, false);
    }
    const INITIAL_CONTEXT_CHANGED: &str = "the text or selection changed before acceptance";
    let initial = run_mta(|| {
        let s = read_snapshot(target)?;
        let context_matches=if reserved {
            super::preview::canonical(&s.before)==super::preview::canonical(expected_before)
                && super::preview::canonical(&s.after)==super::preview::canonical(expected_after)
        }else{
            canonical_newlines(&s.before).ends_with(&canonical_newlines(expected_before))
                && canonical_newlines(&s.after).starts_with(&canonical_newlines(expected_after))
        };
        if !s.selected.is_empty() || !context_matches {
            return Err(Refusal::TargetChanged(INITIAL_CONTEXT_CHANGED.into()));
        }
        Ok((s.before, s.after, s.document))
    });
    if let Err(error) = hook.check_accept(lease, cancel) { return refuse(error, false); }
    let initial = match initial {
        Ok(initial) => initial,
        Err(Refusal::TargetChanged(reason)) => {
            let context_changed = reason == INITIAL_CONTEXT_CHANGED;
            return refuse(InputError::TargetChangedWithDetails(reason), context_changed);
        }
        Err(error) => return refuse(InputError::TargetCheckUnavailable(error.to_string()), false),
    };
    let commit = |input, clipboard_sequence| super::commit_in_unchanged_context(&initial.0, &initial.1,
        || {
            hook.check_accept(lease, cancel)?;
            // Clipboard providers may have blocked after the initial UIA read. Re-read
            // text/caret/selection and full field identity on this worker before input.
            let context = run_mta(|| read_snapshot(target)
                .map(|snapshot| (snapshot.before, snapshot.after, snapshot.selected)))
                .map_err(|error| match error {
                    Refusal::TargetChanged(reason) => InputError::TargetChangedWithDetails(reason),
                    error => InputError::TargetCheckUnavailable(error.to_string()),
                })?;
            hook.check_accept(lease, cancel)?;
            Ok(context)
        },
        || {
            super::native_stage(super::NativeEditStage::Commit);
            hook.commit_accept(&target_hook, lease, cancel, input, clipboard_sequence)
        });
    if reserved {
        // Keep the sole native-tail owner independent of arbitrary delayed
        // clipboard providers. Unicode LINE SEPARATOR is the measured Qt
        // multiline insertion; a bare Enter is never injected here.
        let typed=super::preview::canonical(text).replace('\n',"\u{2028}");
        return commit(AcceptInput::Text(typed),None);
    }
    let can_defer = ACCEPTANCE_CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner()).can_defer(target.pid);
    let prepared = (|| {
        if !can_defer {
            drain_acceptance_clipboard()?;
        }
        prepare_acceptance_clipboard(text, || hook.check_accept(lease, cancel).is_ok())
    })();
    let (sequence, reused) = match prepared {
        Ok(prepared) => prepared,
        Err(_) => {
            restore_after_acceptance_refusal(target.pid, false);
            // Clipboard failure is proof no input was sent; one typed fallback is safe.
            return commit(AcceptInput::Text(text.into()), None);
        }
    };
    let mut outcome = if let Err(error) = hook.check_accept(lease, cancel) {
        AcceptOutcome::refused(error)
    } else {
        commit(AcceptInput::Paste, Some(sequence))
    };
    if let Some((result, try_typed)) = refused_paste(&outcome) {
        finish_acceptance_paste(target.pid, reused, result);
        if try_typed {
            return commit(AcceptInput::Text(text.into()), None);
        }
        return outcome;
    }
    let expected = canonical_newlines(&format!("{}{}{}", initial.0, text, initial.1));
    let confirmation = run_mta(|| {
        super::native_stage(super::NativeEditStage::Readback);
        let started = Instant::now();
        let mut last = initial.2;
        let mut changed_at = started.elapsed();
        let mut changed = false;
        let mut read_succeeded = false;
        loop {
            let elapsed = started.elapsed();
            let matches = canonical_newlines(&last) == expected;
            if matches { return Ok(Some(true)); }
            if cancel.cancelled() || writepilot_hook::now_ms() >= lease.deadline_ms {
                return Ok(None);
            }
            if super::paste_wait_action(false, changed, elapsed, elapsed.saturating_sub(changed_at)) == PasteWaitAction::Done {
                return Ok(read_succeeded.then_some(false));
            }
            std::thread::sleep(super::PASTE_POLL_INTERVAL.min(PASTE_MAX_WAIT.saturating_sub(elapsed)));
            if let Ok(snapshot) = read_snapshot(target) {
                read_succeeded = true;
                if snapshot.document != last { last = snapshot.document; changed_at = started.elapsed(); changed = true; }
            }
        }
    }).ok().flatten();
    if confirmation == Some(true) { outcome.mutation = MutationRisk::Confirmed; }
    let interrupted = cancel.cancelled() || writepilot_hook::now_ms() >= lease.deadline_ms;
    let result = PasteResult::from_readback(confirmation, interrupted);
    finish_acceptance_paste(target.pid, reused, result);
    outcome
}

pub fn paste_text(
    text: &str,
    target: &writepilot_field::Target,
    hook: &writepilot_hook::Hook,
) -> Result<(), Refusal> {
    // Take the UIA snapshot before touching the clipboard or sending Ctrl+V.
    let initial = run_mta(|| {
        read_snapshot(target).map(|snapshot| {
            (snapshot.before, snapshot.after, snapshot.document)
        })
    });
    let _transaction = CLIPBOARD_TRANSACTION.lock().unwrap_or_else(|e| e.into_inner());
    let saved = replace_clipboard(text).map_err(|error| {
        Refusal::InputFailed(format!("could not save or replace the clipboard: {error}"))
    })?;
    let hook_target = writepilot_hook::Target {
        foreground: target.foreground,
        focus: target.focus,
        pid: target.pid,
        element_id: target.element_id.clone(),
    };
    if let Err(error) = hook.send_paste_delayed(&hook_target) {
        restore_clipboard(saved);
        return Err(Refusal::InputFailed(error.to_string()));
    }

    if let Ok((before, after, document)) = initial {
        let expected = canonical_newlines(&format!("{}{}{}", before, text, after));
        let target = target.clone();
        let _ = run_mta(move || {
            let started = Instant::now();
            let mut last = document;
            let mut changed_at = started.elapsed();
            let mut changed = false;
            loop {
                let elapsed = started.elapsed();
                let matches = canonical_newlines(&last) == expected;
                if super::paste_wait_action(matches, changed, elapsed, elapsed.saturating_sub(changed_at)) == PasteWaitAction::Done {
                    break;
                }
                std::thread::sleep(super::PASTE_POLL_INTERVAL.min(PASTE_MAX_WAIT - elapsed));
                if let Ok(snapshot) = read_snapshot(&target) {
                    if snapshot.document != last {
                        last = snapshot.document;
                        changed_at = started.elapsed();
                        changed = true;
                    }
                }
            }
            // Even an exact readback can race the recipient's clipboard read; retain the
            // same quiet window used by Rewrite before restoring the user's clipboard.
            std::thread::sleep(super::CONFIRM_QUIET_PERIOD);
            Ok(())
        });
    } else {
        std::thread::sleep(PASTE_FALLBACK_DELAY);
    }
    restore_clipboard(saved);
    Ok(())
}

fn confirm_after_replace(capture: &Capture, new_text: &str, wait: bool) -> Confirmation {
    let target = capture.target.clone();
    let expected = canonical_newlines(&format!("{}{}{}", capture.before, new_text, capture.after));
    match run_mta(move || {
        let snapshot = if wait {
            let started = Instant::now();
            wait_for_expected_or_stable(
                &expected,
                || read_snapshot(&target),
                |snapshot| canonical_newlines(&snapshot.document),
                || started.elapsed(),
                std::thread::sleep,
            )?
        } else {
            read_snapshot(&target)?
        };
        Ok(confirmation_for_snapshot(capture, new_text, &snapshot))
    }) {
        Ok(confirmation) => confirmation,
        Err(reason) => Confirmation::NotReplaced {
            reason: reason.to_string(),
            variant_left_in_clipboard: false,
        },
    }
}

fn confirmation_for_snapshot(
    capture: &Capture,
    new_text: &str,
    snapshot: &Snapshot,
) -> Confirmation {
    let hwnd = HWND(capture.target.focus as *mut _);
    let expected = canonical_newlines(&format!("{}{}{}", capture.before, new_text, capture.after));
    let actual = canonical_newlines(&snapshot.document);
    let target_matches = same_target(&snapshot.target, &capture.target);
    if actual == expected && target_matches {
        let expected_caret =
            native_text_index(hwnd, &capture.before) + native_text_index(hwnd, new_text);
        let caret = collapsed_caret_utf16(snapshot);
        if caret == Some(expected_caret) {
            return Confirmation::Replaced;
        }
    }
    if actual
        == canonical_newlines(&format!(
            "{}{}{}",
            capture.before, capture.selected, capture.after
        ))
    {
        return Confirmation::NotReplaced {
            reason: "the captured text is unchanged".into(),
            variant_left_in_clipboard: false,
        };
    }
    let before = canonical_newlines(&capture.before);
    let after = canonical_newlines(&capture.after);
    if target_matches
        && actual.starts_with(&before)
        && actual.ends_with(&after)
        && actual.len() >= before.len() + after.len()
    {
        let end = actual.len() - after.len();
        if let Some(inserted) = actual.get(before.len()..end) {
            return Confirmation::PartiallyReplaced {
                inserted: inserted.to_owned(),
                document: actual,
            };
        }
    }
    Confirmation::NotReplaced {
        reason: "the document or focused field differs from the expected replacement".into(),
        variant_left_in_clipboard: false,
    }
}

fn replace_on_mta(
    capture: &Capture,
    new_text: &str,
    hook: &writepilot_hook::Hook,
    mutation_attempted: &mut bool,
) -> Result<(bool, Option<SavedClipboard>), Refusal> {
    let check_source = |snapshot: &Snapshot| {
        let state = capture.source_state(&as_capture(snapshot), &snapshot.document);
        if state == SourceState::Changed {
            return Err(Refusal::TargetChanged(
                "the field, range, document, or focus changed while Rewrite was running".into(),
            ));
        }
        Ok(state)
    };
    let current = read_snapshot(&capture.target)?;
    check_source(&current)?;
    let hwnd = HWND(capture.target.focus as *mut _);
    if is_higher_integrity(hwnd).map_err(Refusal::FieldUnavailable)? {
        return Err(Refusal::TargetChanged(
            "the target application runs at a higher privilege level".into(),
        ));
    }

    if is_edit_control(hwnd) {
        let start = native_text_index(hwnd, &capture.before);
        let end = start.saturating_add(native_text_index(hwnd, &capture.selected));
        let start = i32::try_from(start).map_err(|_| {
            Refusal::UnsupportedReplacement(
                "the selection is outside the native control range".into(),
            )
        })?;
        let end = i32::try_from(end).map_err(|_| {
            Refusal::UnsupportedReplacement(
                "the selection is outside the native control range".into(),
            )
        })?;
        let native_text = normalize_newlines(hwnd, new_text);
        let wide: Vec<u16> = native_text.encode_utf16().chain([0]).collect();
        let just_before = read_snapshot(&capture.target)?;
        check_source(&just_before)?;
        if unsafe { GetForegroundWindow() }.0 as isize != capture.target.foreground {
            return Err(Refusal::TargetChanged(
                "foreground window changed immediately before replacement".into(),
            ));
        }
        if set_native_selection(hwnd, start, end)
            && unsafe { GetForegroundWindow() }.0 as isize == capture.target.foreground
            && read_snapshot(&capture.target).is_ok_and(|selected| {
                native_selection_matches(
                    (capture.start_utf16, capture.end_utf16),
                    (selected.start_utf16, selected.end_utf16),
                ) && ensure_capture_matches(capture, &selected).is_ok()
            })
        {
            let mut keyboard_delay = hook.delay_user_keyboard();
            // A timeout cannot prove that the target did not process EM_REPLACESEL.
            *mutation_attempted = true;
            let sent = send_timeout(
                hwnd,
                EM_REPLACESEL_VALUE,
                WPARAM(1),
                LPARAM(wide.as_ptr() as isize),
            );
            let delay = keyboard_delay.finish();
            if sent {
                // The confirmation read decides the outcome; an expired delay is only a note.
                return Ok((false, None));
            }
            delay.map_err(|error| Refusal::InputFailed(error.to_string()))?;
        }
    }

    if capture.multiline && !can_confirm_multiline(&current) {
        return Err(Refusal::UnverifiableMultiline);
    }
    // Restore and verify the UIA selection before the hook delays physical keys for SendInput.
    let just_before = read_snapshot(&capture.target)?;
    let state = check_source(&just_before)?;
    let target = writepilot_hook::Target {
        foreground: capture.target.foreground,
        focus: capture.target.focus,
        pid: capture.target.pid,
        element_id: capture.target.element_id.clone(),
    };
    let captured_bounds = (capture.start_utf16, capture.end_utf16);
    let live_bounds = (just_before.start_utf16, just_before.end_utf16);
    let selected = if state == SourceState::Reselect || should_reselect(captured_bounds, live_bounds) {
        let range = unsafe { just_before.document_range.Clone() }.map_err(uia_unavailable)?;
        move_range(
            &range,
            capture.start_utf16,
            capture.end_utf16,
            just_before.document.encode_utf16().count(),
        )?;
        let expected = read_range_snapshot(
            &capture.target,
            just_before.document_range,
            just_before.document,
            range,
        )?;
        if (expected.start_utf16, expected.end_utf16) != captured_bounds
            || expected.selected != capture.selected
        {
            return Err(Refusal::FieldUnavailable(
                "provider could not locate the rewrite range".into(),
            ));
        }

        let before_select = read_snapshot(&capture.target)?;
        check_source(&before_select)?;
        if unsafe { GetForegroundWindow() }.0 as isize != capture.target.foreground {
            return Err(Refusal::TargetChanged(
                "foreground window changed immediately before replacement".into(),
            ));
        }
        unsafe { expected.range.Select() }.map_err(|error| {
            Refusal::TargetChanged(format!("could not restore the captured range: {error}"))
        })?;
        wait_for_ui_selection(
            &before_select.document,
            (before_select.start_utf16, before_select.end_utf16),
            captured_bounds,
            || read_snapshot(&capture.target),
        )?;
        read_snapshot_after_restore(&capture.target)?
    } else {
        just_before
    };
    ensure_capture_matches(capture, &selected)?;
    let saved = paste_rewrite(new_text, || {
        let prior_attempt = *mutation_attempted;
        // Preserve uncertainty even if the worker unwinds inside the hook call.
        *mutation_attempted = true;
        let result = hook.send_paste_delayed(&target);
        *mutation_attempted = prior_attempt || paste_may_have_changed_text(&result);
        result
    })?;
    Ok((true, Some(saved)))
}

/// Rewrite inserts a whole variant or leaves it available for Copy. Failure to prepare the
/// clipboard must never turn into character-by-character input.
fn paste_rewrite(
    new_text: &str,
    paste: impl FnOnce() -> Result<(), writepilot_hook::InputError>,
) -> Result<SavedClipboard, Refusal> {
    let saved = replace_clipboard(new_text).map_err(|error| {
        Refusal::InputFailed(format!("could not prepare the clipboard; the variant remains available for Copy: {error}"))
    })?;
    if let Err(error) = paste() {
        restore_clipboard(saved);
        return Err(Refusal::InputFailed(error.to_string()));
    }
    Ok(saved)
}

fn read_snapshot(target: &writepilot_field::Target) -> Result<Snapshot, Refusal> {
    read_focused_snapshot(target, false)
}

pub(super) fn preview_source(target: &writepilot_field::Target, before: &str) -> Result<(), Refusal> {
    let snapshot = read_snapshot(target)?;
    if snapshot.selected.is_empty() && super::preview::canonical(&snapshot.document) == before
        && super::preview::canonical(&snapshot.before) == before && snapshot.after.is_empty() {
        Ok(())
    } else {
        Err(Refusal::TargetChanged("native preview requires the verified complete document at its end".into()))
    }
}

fn read_snapshot_after_restore(target: &writepilot_field::Target) -> Result<Snapshot, Refusal> {
    read_focused_snapshot(target, true)
}

fn automation() -> Result<IUIAutomation, Refusal> {
    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) }.map_err(
            |error| Refusal::FieldUnavailable(format!("UI Automation unavailable: {error}")),
        )?;
    let automation2: IUIAutomation2 = automation.cast().map_err(|error| {
        Refusal::FieldUnavailable(format!("UI Automation timeouts unavailable: {error}"))
    })?;
    unsafe {
        automation2.SetConnectionTimeout(2000).and_then(|()| {
            automation2.SetTransactionTimeout(2000)
        })
    }
    .map_err(|error| {
        Refusal::FieldUnavailable(format!("could not set UI Automation timeouts: {error}"))
    })?;
    Ok(automation)
}

fn read_focused_snapshot(
    target: &writepilot_field::Target,
    after_restore: bool,
) -> Result<Snapshot, Refusal> {
    super::native_stage(super::NativeEditStage::Snapshot);
    let element = focused_element(&automation()?, target)?;
    read_element_snapshot(&element, target, after_restore)
}

fn focused_element(
    automation: &IUIAutomation,
    target: &writepilot_field::Target,
) -> Result<IUIAutomationElement, Refusal> {
    if unsafe { GetForegroundWindow() }.0 as isize != target.foreground {
        return Err(Refusal::TargetChanged("foreground window changed".into()));
    }
    let element = unsafe { automation.GetFocusedElement() }.map_err(|error| {
        Refusal::FieldUnavailable(format!("focused field unavailable: {error}"))
    })?;
    let element_hwnd = unsafe { element.CurrentNativeWindowHandle() }
        .map_err(|e| Refusal::FieldUnavailable(e.to_string()))?;
    let foreground = unsafe { GetForegroundWindow() };
    let foreground_thread = unsafe { GetWindowThreadProcessId(foreground, None) };
    let mut gui = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetGUIThreadInfo(foreground_thread, &mut gui) }
        .map_err(|e| Refusal::FieldUnavailable(e.to_string()))?;
    let focus = gui.hwndFocus;
    let relation =
        writepilot_hook::element_window_relation(element_hwnd.0 as isize, focus.0 as isize);
    if foreground.0 as isize != target.foreground
        || focus.0.is_null()
        || focus.0 as isize != target.focus
        || relation == writepilot_hook::ElementWindowRelation::Different
    {
        return Err(Refusal::TargetChanged(
            "foreground window or focused field changed".into(),
        ));
    }
    let pid = window_pid(HWND(target.focus as *mut _));
    let element_pid = unsafe { element.CurrentProcessId() }
        .map_err(|e| Refusal::FieldUnavailable(e.to_string()))?;
    let element_hwnd = unsafe { element.CurrentNativeWindowHandle() }
        .map_err(|e| Refusal::FieldUnavailable(e.to_string()))?;
    let class = unsafe { element.CurrentClassName() }
        .map(|v| v.to_string())
        .unwrap_or_else(|e| format!("unavailable: {e}"));
    let control_type = unsafe { element.CurrentControlType() }
        .map(|v| v.0)
        .map(|v| v.to_string())
        .unwrap_or_else(|e| format!("unavailable: {e}"));
    let framework = unsafe { element.CurrentFrameworkId() }
        .map(|v| v.to_string())
        .unwrap_or_else(|e| format!("unavailable: {e}"));
    let runtime_id =
        unsafe { element.GetRuntimeId() }.map_err(|e| Refusal::FieldUnavailable(e.to_string()))?;
    let element_id = unsafe { copy_runtime_id(runtime_id) }.map_err(Refusal::FieldUnavailable)?;
    let expected_identity = writepilot_hook::TargetIdentity {
        foreground: target.foreground,
        focus: target.focus,
        pid: target.pid,
        element_id: target.element_id.clone(),
        element_window: writepilot_hook::ElementWindowRelation::Same,
    };
    let current_identity = writepilot_hook::TargetIdentity {
        foreground: foreground.0 as isize,
        focus: focus.0 as isize,
        pid,
        element_id: element_id.clone(),
        element_window: relation,
    };
    if !writepilot_hook::element_process_matches(target.pid, pid, element_pid)
        || !expected_identity.matches_in_window_tree(&current_identity, relation)
    {
        return Err(Refusal::TargetChanged(format!(
            "the focused field identity changed; compared expected={{foreground=0x{:X}, focus=0x{:X}, pid={}, RuntimeId={:?}}} with observed={{foreground=0x{:X}, focus=0x{:X}, focus_pid={}, UIA.CurrentProcessId={}, UIA.CurrentNativeWindowHandle=0x{:X}, class={class:?}, control_type={control_type}, FrameworkId={framework:?}, RuntimeId={element_id:?}, obtained_on_thread={:?}, COM=MTA}}",
            target.foreground,
            target.focus,
            target.pid,
            target.element_id,
            foreground.0 as isize,
            focus.0 as isize,
            pid,
            element_pid,
            element_hwnd.0 as isize,
            std::thread::current().id()
        )));
    }
    Ok(element)
}

fn read_element_snapshot(
    element: &IUIAutomationElement,
    target: &writepilot_field::Target,
    after_restore: bool,
) -> Result<Snapshot, Refusal> {
    if unsafe { element.CurrentIsPassword() }
        .map_err(|e| Refusal::FieldUnavailable(e.to_string()))?
        .as_bool()
    {
        return Err(Refusal::FieldUnavailable(
            "password fields cannot be rewritten".into(),
        ));
    }
    let pattern: IUIAutomationTextPattern =
        unsafe { element.GetCurrentPatternAs(UIA_TextPatternId) }
            .map_err(|e| Refusal::FieldUnavailable(format!("text range is unavailable: {e}")))?;
    let document_range =
        unsafe { pattern.DocumentRange() }.map_err(|e| Refusal::FieldUnavailable(e.to_string()))?;
    let document = unsafe { document_range.GetText(MAX_DOCUMENT_UTF16) }
        .map_err(|e| Refusal::FieldUnavailable(e.to_string()))?
        .to_string();
    if document.encode_utf16().count() >= MAX_DOCUMENT_UTF16 as usize {
        return Err(Refusal::FieldUnavailable(
            "document exceeds the supported read limit".into(),
        ));
    }
    let ranges = unsafe { pattern.GetSelection() }
        .map_err(|e| Refusal::FieldUnavailable(format!("selection is unavailable: {e}")))?;
    let selection_count =
        unsafe { ranges.Length() }.map_err(|e| Refusal::FieldUnavailable(e.to_string()))?;
    if after_restore && selection_count == 0 {
        return Err(Refusal::TargetChanged(
            "the field dropped the selection when it was restored".into(),
        ));
    }
    if selection_count != 1 {
        return Err(Refusal::FieldUnavailable(
            "UI Automation did not return one selection range".into(),
        ));
    }
    let range =
        unsafe { ranges.GetElement(0) }.map_err(|e| Refusal::FieldUnavailable(e.to_string()))?;
    read_range_snapshot(target, document_range, document, range)
}

fn read_range_snapshot(
    target: &writepilot_field::Target,
    document_range: IUIAutomationTextRange,
    document: String,
    range: IUIAutomationTextRange,
) -> Result<Snapshot, Refusal> {
    let selected = unsafe { range.GetText(MAX_DOCUMENT_UTF16) }
        .map_err(|e| Refusal::FieldUnavailable(e.to_string()))?
        .to_string();
    let prefix_range =
        unsafe { document_range.Clone() }.map_err(|e| Refusal::FieldUnavailable(e.to_string()))?;
    unsafe {
        prefix_range.MoveEndpointByRange(
            TextPatternRangeEndpoint_End,
            &range,
            TextPatternRangeEndpoint_Start,
        )
    }
    .map_err(|e| Refusal::FieldUnavailable(e.to_string()))?;
    let before = unsafe { prefix_range.GetText(MAX_DOCUMENT_UTF16) }
        .map_err(|e| Refusal::FieldUnavailable(e.to_string()))?
        .to_string();
    let suffix_range =
        unsafe { document_range.Clone() }.map_err(|e| Refusal::FieldUnavailable(e.to_string()))?;
    unsafe {
        suffix_range.MoveEndpointByRange(
            TextPatternRangeEndpoint_Start,
            &range,
            TextPatternRangeEndpoint_End,
        )
    }
    .map_err(|e| Refusal::FieldUnavailable(e.to_string()))?;
    let after = unsafe { suffix_range.GetText(MAX_DOCUMENT_UTF16) }
        .map_err(|e| Refusal::FieldUnavailable(e.to_string()))?
        .to_string();
    if format!("{before}{selected}{after}") != document {
        return Err(Refusal::FieldUnavailable(
            "selection ranges do not reconstruct the complete document".into(),
        ));
    }
    let start_utf16 = before.encode_utf16().count();
    let end_utf16 = start_utf16 + selected.encode_utf16().count();
    let multiline = document.contains(['\n', '\r']);
    Ok(Snapshot {
        target: target.clone(),
        selected,
        before,
        after,
        document,
        start_utf16,
        end_utf16,
        multiline,
        document_range,
        range,
    })
}

fn move_range(
    range: &windows::Win32::UI::Accessibility::IUIAutomationTextRange,
    start: usize,
    end: usize,
    document_units: usize,
) -> Result<(), Refusal> {
    let start = i32::try_from(start)
        .map_err(|_| Refusal::FieldUnavailable("range start is too large".into()))?;
    let tail = i32::try_from(document_units.saturating_sub(end))
        .map_err(|_| Refusal::FieldUnavailable("range end is too large".into()))?;
    unsafe {
        range
            .MoveEndpointByUnit(TextPatternRangeEndpoint_Start, TextUnit_Character, start)
            .map_err(|e| Refusal::FieldUnavailable(e.to_string()))?;
        range
            .MoveEndpointByUnit(TextPatternRangeEndpoint_End, TextUnit_Character, -tail)
            .map_err(|e| Refusal::FieldUnavailable(e.to_string()))?;
    }
    Ok(())
}

fn ensure_capture_matches(capture: &Capture, current: &Snapshot) -> Result<(), Refusal> {
    if !capture.matches_selection(&as_capture(current)) {
        return Err(Refusal::TargetChanged(
            "the field, range, document, or focus changed while Rewrite was running".into(),
        ));
    }
    Ok(())
}

fn as_capture(snapshot: &Snapshot) -> Capture {
    Capture {
        target: snapshot.target.clone(),
        selected: snapshot.selected.clone(),
        before: snapshot.before.clone(),
        after: snapshot.after.clone(),
        document_fingerprint: fingerprint(&snapshot.document),
        document_utf16_len: snapshot.document.encode_utf16().count(),
        start_utf16: snapshot.start_utf16,
        end_utf16: snapshot.end_utf16,
        multiline: snapshot.multiline,
        original_caret_utf16: None,
    }
}

fn same_target(a: &writepilot_field::Target, b: &writepilot_field::Target) -> bool {
    a.foreground == b.foreground
        && a.focus == b.focus
        && a.pid == b.pid
        && a.element_id == b.element_id
}

fn collapsed_caret_utf16(snapshot: &Snapshot) -> Option<usize> {
    let selection = unsafe { snapshot.range.GetText(1) }.ok()?.to_string();
    if !selection.is_empty() {
        return None;
    }
    Some(snapshot.before.encode_utf16().count())
}

fn can_confirm_multiline(snapshot: &Snapshot) -> bool {
    snapshot.multiline && snapshot.document.len() < MAX_DOCUMENT_UTF16 as usize * 4
}

fn is_edit_control(hwnd: HWND) -> bool {
    let mut name = [0u16; 128];
    let count = unsafe { GetClassNameW(hwnd, &mut name) };
    if count <= 0 {
        return false;
    }
    let class = OsString::from_wide(&name[..count as usize])
        .to_string_lossy()
        .to_ascii_lowercase();
    class == "edit" || class.starts_with("richedit") || class.starts_with("richerichedit")
}

fn set_native_selection(hwnd: HWND, start: i32, end: i32) -> bool {
    send_timeout(
        hwnd,
        EM_SETSEL_VALUE,
        WPARAM(start as usize),
        LPARAM(end as isize),
    )
}

fn is_rich_edit(hwnd: HWND) -> bool {
    let mut name = [0u16; 128];
    let count = unsafe { GetClassNameW(hwnd, &mut name) };
    count > 0
        && OsString::from_wide(&name[..count as usize])
            .to_string_lossy()
            .to_ascii_lowercase()
            .starts_with("richedit")
}

fn normalize_newlines(hwnd: HWND, text: &str) -> String {
    let logical = text.replace("\r\n", "\n").replace('\r', "\n");
    if is_rich_edit(hwnd) {
        logical.replace('\n', "\r")
    } else {
        logical.replace('\n', "\r\n")
    }
}

fn native_text_index(hwnd: HWND, text: &str) -> usize {
    normalize_newlines(hwnd, text).encode_utf16().count()
}

fn canonical_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn send_timeout(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
    let mut result = 0usize;
    unsafe {
        SendMessageTimeoutW(
            hwnd,
            message,
            wparam,
            lparam,
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            TIMEOUT_MS,
            Some(&mut result as *mut usize),
        )
        .0 != 0
    }
}

fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

/// Own only real handles returned by OpenProcess/OpenProcessToken. The current
/// process pseudo-handle remains borrowed and never reaches this destructor.
struct QueryHandle(HANDLE);
impl Drop for QueryHandle {fn drop(&mut self){unsafe{let _=CloseHandle(self.0);}}}

fn is_higher_integrity(hwnd: HWND) -> Result<bool, String> {
    let target = QueryHandle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, window_pid(hwnd)) }
        .map_err(|e| format!("could not inspect target privilege level: {e}"))?);
    let current = unsafe { GetCurrentProcess() };
    let target_level = integrity_level(target.0)?;
    let current_level = integrity_level(current)?;
    Ok(target_level > current_level)
}

fn integrity_level(process: windows::Win32::Foundation::HANDLE) -> Result<u32, String> {
    let mut token = windows::Win32::Foundation::HANDLE::default();
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.map_err(|e| e.to_string())?;
    let token=QueryHandle(token);
    let mut required = 0u32;
    let _ = unsafe {
        windows::Win32::Security::GetTokenInformation(
            token.0,
            TokenIntegrityLevel,
            None,
            0,
            &mut required,
        )
    };
    if required == 0 {
        return Err("could not read process integrity level".into());
    }
    let mut buffer = vec![0u8; required as usize];
    unsafe {
        windows::Win32::Security::GetTokenInformation(
            token.0,
            TokenIntegrityLevel,
            Some(buffer.as_mut_ptr().cast()),
            required,
            &mut required,
        )
        .map_err(|e| e.to_string())?;
    }
    let label = unsafe { &*(buffer.as_ptr() as *const TOKEN_MANDATORY_LABEL) };
    let sid = label.Label.Sid;
    let count = unsafe { windows::Win32::Security::GetSidSubAuthorityCount(sid) };
    if count.is_null() {
        return Err("target integrity SID is invalid".into());
    }
    let rid = unsafe {
        windows::Win32::Security::GetSidSubAuthority(sid, u32::from(*count).saturating_sub(1))
    };
    if rid.is_null() {
        return Err("target integrity RID is invalid".into());
    }
    let level = unsafe { *rid };
    Ok(level)
}

unsafe fn copy_runtime_id(
    array: *mut windows::Win32::System::Com::SAFEARRAY,
) -> Result<Vec<i32>, String> {
    if array.is_null() {
        return Err("UIA RuntimeId is missing".into());
    }
    let bounds = unsafe { SafeArrayGetLBound(array, 1) }
        .and_then(|low| unsafe { SafeArrayGetUBound(array, 1) }.map(|high| (low, high)));
    let (low, high) = match bounds {
        Ok((low, high)) if high >= low && high - low <= 64 => (low, high),
        _ => {
            unsafe {
                let _ = SafeArrayDestroy(array);
            }
            return Err("UIA RuntimeId has invalid bounds".into());
        }
    };
    let mut ids = Vec::with_capacity((high - low + 1) as usize);
    for index in low..=high {
        let mut value = 0;
        if let Err(error) =
            unsafe { SafeArrayGetElement(array, &index, (&mut value as *mut i32).cast()) }
        {
            unsafe {
                let _ = SafeArrayDestroy(array);
            }
            return Err(error.to_string());
        }
        ids.push(value);
    }
    unsafe {
        let _ = SafeArrayDestroy(array);
    }
    Ok(ids)
}

fn run_mta<T: Send>(operation: impl FnOnce() -> Result<T, Refusal> + Send) -> Result<T, Refusal> {
    std::thread::scope(|scope| {
        scope
            .spawn(move || {
                if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
                    return Err(Refusal::FieldUnavailable(
                        "could not initialize UI Automation worker".into(),
                    ));
                }
                let result = operation();
                unsafe {
                    CoUninitialize();
                }
                result
            })
            .join()
            .map_err(|_| {
                Refusal::FieldUnavailable("UI Automation worker stopped unexpectedly".into())
            })?
    })
}

#[cfg(test)]
mod clipboard_tests {
    use super::*;
    use windows::core::{HSTRING, w};
    use windows::Win32::Foundation::GENERIC_ALL;
    use windows::Win32::Graphics::Gdi::{
        BITMAP, CloseEnhMetaFile, CloseMetaFile, CreateBitmap, CreateEnhMetaFileW,
        CreateMetaFileW, CreatePalette, GetBitmapBits, GetEnhMetaFileBits, GetMetaFileBitsEx,
        GetObjectW, GetPaletteEntries, HBITMAP, HENHMETAFILE, HGDIOBJ, HPALETTE,
        LOGPALETTE, MM_ANISOTROPIC, PALETTEENTRY, Rectangle, SetMapMode,
    };
    use windows::Win32::System::DataExchange::{GetClipboardOwner, METAFILEPICT};
    use windows::Win32::System::StationsAndDesktops::{
        CreateDesktopW, CreateWindowStationW, DESKTOP_CONTROL_FLAGS,
        SetProcessWindowStation, SetThreadDesktop,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CWF_CREATE_ONLY, CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP,
    };

    // The child owns a new station and desktop: no test reads or changes the user's clipboard.
    // Process exit closes their handles even after a failed assertion. There is no visible window.
    fn private_clipboard() {
        unsafe {
            let name = HSTRING::from(format!("WritePilotClipboardTest-{}", std::process::id()));
            let station = CreateWindowStationW(&name, CWF_CREATE_ONLY, GENERIC_ALL.0, None)
                .expect("create a fresh test window station");
            SetProcessWindowStation(station).expect("use the test window station");
            let desktop = CreateDesktopW(w!("ClipboardTest"), None, None, DESKTOP_CONTROL_FLAGS(0), GENERIC_ALL.0, None)
                .expect("create the test desktop");
            SetThreadDesktop(desktop).expect("use the test desktop");
        }
    }

    fn seed(text: &str, extra: Option<(u32, &[u8])>) {
        unsafe {
            let owner = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WS_POPUP,
                0, 0, 0, 0, None, None, None, None).unwrap();
            OpenClipboard(Some(owner)).unwrap();
            EmptyClipboard().unwrap();
            set_clipboard_data(CF_UNICODETEXT_VALUE, &wide_clipboard(text)).unwrap();
            if let Some((format, bytes)) = extra {
                set_clipboard_data(format, bytes).unwrap();
            }
            CloseClipboard().unwrap();
            DestroyWindow(owner).unwrap();
        }
    }

    fn read_format(format: u32) -> Vec<u8> {
        unsafe {
            OpenClipboard(None).unwrap();
            let memory = HGLOBAL(GetClipboardData(format).unwrap().0);
            let len = GlobalSize(memory);
            let ptr = GlobalLock(memory);
            assert!(!ptr.is_null());
            let bytes = std::slice::from_raw_parts(ptr.cast::<u8>(), len).to_vec();
            let _ = GlobalUnlock(memory);
            CloseClipboard().unwrap();
            bytes
        }
    }

    fn text() -> String {
        let bytes = read_format(CF_UNICODETEXT_VALUE);
        let wide: Vec<_> = bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]]))
            .take_while(|c| *c != 0).collect();
        String::from_utf16(&wide).unwrap()
    }

    // Only the METAFILEPICT container is memory. Bitmap, palette, and enhanced metafile
    // handles must never reach GlobalSize/GlobalLock, including in this regression test.
    fn make_graphic(format: u32) -> HANDLE {
        unsafe {
            match format {
                2 | 130 => {
                    let pixel = 0x00112233u32;
                    let bitmap = CreateBitmap(1, 1, 1, 32, Some((&pixel as *const u32).cast()));
                    assert!(!bitmap.is_invalid());
                    HANDLE(bitmap.0)
                }
                9 => {
                    let palette = CreatePalette(&LOGPALETTE { palVersion: 0x300, palNumEntries: 1,
                        palPalEntry: [PALETTEENTRY { peRed: 3, peGreen: 17, peBlue: 251, peFlags: 0 }] });
                    assert!(!palette.is_invalid());
                    HANDLE(palette.0)
                }
                3 | 131 => {
                    let dc = CreateMetaFileW(windows::core::PCWSTR::null());
                    assert!(!dc.is_invalid());
                    assert_ne!(SetMapMode(dc, MM_ANISOTROPIC), 0);
                    assert!(Rectangle(dc, 1, 2, 11, 22).as_bool());
                    let metafile = CloseMetaFile(dc);
                    assert!(!metafile.is_invalid());
                    let memory = GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of::<METAFILEPICT>()).unwrap();
                    let ptr = GlobalLock(memory).cast::<METAFILEPICT>();
                    assert!(!ptr.is_null());
                    ptr.write(METAFILEPICT { mm: MM_ANISOTROPIC.0, xExt: 110, yExt: 220, hMF: metafile });
                    let _ = GlobalUnlock(memory);
                    HANDLE(memory.0)
                }
                14 | 142 => {
                    let dc = CreateEnhMetaFileW(None, windows::core::PCWSTR::null(), None, windows::core::PCWSTR::null());
                    assert!(!dc.is_invalid());
                    assert!(Rectangle(dc, 1, 2, 11, 22).as_bool());
                    let metafile = CloseEnhMetaFile(dc);
                    assert!(!metafile.is_invalid());
                    HANDLE(metafile.0)
                }
                _ => panic!("unrecognized synthetic graphic format {format}"),
            }
        }
    }

    fn graphic_bytes(format: u32) -> Vec<u8> {
        let owner = OpenClipboardOwner::open().unwrap();
        let bytes = unsafe {
            let handle = GetClipboardData(format).unwrap();
            match format {
                2 | 130 => {
                    let mut bitmap = BITMAP::default();
                    assert_eq!(GetObjectW(HGDIOBJ(handle.0), std::mem::size_of::<BITMAP>() as i32,
                        Some((&mut bitmap as *mut BITMAP).cast())), std::mem::size_of::<BITMAP>() as i32);
                    assert_eq!((bitmap.bmWidth, bitmap.bmHeight, bitmap.bmPlanes, bitmap.bmBitsPixel), (1, 1, 1, 32));
                    let mut pixels = vec![0u8; 4];
                    assert_eq!(GetBitmapBits(HBITMAP(handle.0), 4, pixels.as_mut_ptr().cast()), 4);
                    assert_eq!(pixels, [0x33, 0x22, 0x11, 0]);
                    pixels
                }
                9 => {
                    let mut entries = [PALETTEENTRY::default()];
                    assert_eq!(GetPaletteEntries(HPALETTE(handle.0), 0, Some(&mut entries)), 1);
                    let entry = entries[0];
                    let bytes = vec![entry.peRed, entry.peGreen, entry.peBlue, entry.peFlags];
                    assert_eq!(bytes, [3, 17, 251, 0]);
                    bytes
                }
                3 | 131 => {
                    let memory = HGLOBAL(handle.0);
                    let ptr = GlobalLock(memory).cast::<METAFILEPICT>();
                    assert!(!ptr.is_null());
                    let picture = ptr.read();
                    let _ = GlobalUnlock(memory);
                    assert_eq!((picture.mm, picture.xExt, picture.yExt), (MM_ANISOTROPIC.0, 110, 220));
                    let count = GetMetaFileBitsEx(picture.hMF, 0, None);
                    assert!(count > 18, "the nested metafile retains its drawing records");
                    let mut bytes = vec![0; count as usize];
                    assert_eq!(GetMetaFileBitsEx(picture.hMF, count, Some(bytes.as_mut_ptr().cast())), count);
                    bytes
                }
                14 | 142 => {
                    let metafile = HENHMETAFILE(handle.0);
                    let count = GetEnhMetaFileBits(metafile, None);
                    assert!(count > 128, "the enhanced metafile retains its drawing records");
                    let mut bytes = vec![0; count as usize];
                    assert_eq!(GetEnhMetaFileBits(metafile, Some(&mut bytes)), count);
                    bytes
                }
                _ => panic!("unrecognized synthetic graphic format {format}"),
            }
        };
        owner.close().unwrap();
        bytes
    }

    // GetObjectType still reports a type for deleted handles on the target Windows build.
    // Read through the actual typed API; the plain-delete control below verifies this oracle.
    fn graphic_read_size(format: u32, gdi: HGDIOBJ) -> u32 {
        unsafe {
            match format {
                2 | 130 => {
                    let mut bitmap = BITMAP::default();
                    GetObjectW(gdi, std::mem::size_of::<BITMAP>() as i32,
                        Some((&mut bitmap as *mut BITMAP).cast())) as u32
                }
                9 => GetPaletteEntries(HPALETTE(gdi.0), 0, None),
                3 | 131 => GetMetaFileBitsEx(HMETAFILE(gdi.0), 0, None),
                14 | 142 => GetEnhMetaFileBits(HENHMETAFILE(gdi.0), None),
                _ => unreachable!(),
            }
        }
    }

    fn assert_plain_delete_invalidates_typed_read(format: u32) {
        let handle = make_graphic(format);
        let gdi = unsafe {
            if matches!(format, 3 | 131) {
                let ptr = GlobalLock(HGLOBAL(handle.0)).cast::<METAFILEPICT>();
                assert!(!ptr.is_null());
                let nested = HGDIOBJ((*ptr).hMF.0);
                let _ = GlobalUnlock(HGLOBAL(handle.0));
                nested
            } else { HGDIOBJ(handle.0) }
        };
        assert_ne!(graphic_read_size(format, gdi), 0);
        unsafe {
            let deleted = match format {
                2 | 130 | 9 => DeleteObject(gdi),
                3 | 131 => DeleteMetaFile(HMETAFILE(gdi.0)),
                14 | 142 => DeleteEnhMetaFile(Some(HENHMETAFILE(gdi.0))),
                _ => unreachable!(),
            };
            assert!(deleted.as_bool());
            assert_eq!(graphic_read_size(format, gdi), 0, "control: the typed API must reject a deleted graphic");
            if matches!(format, 3 | 131) { let _ = GlobalFree(Some(HGLOBAL(handle.0))); }
        }
    }

    #[test]
    fn clipboard_graphics_round_trip_preserves_typed_objects() {
        const CHILD: &str = "WRITEPILOT_CLIPBOARD_GRAPHICS_CHILD";
        let Some(format) = std::env::var_os(CHILD) else {
            let mut failures = Vec::new();
            for format in [2, 9, 3, 14, 130, 131, 142] {
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "windows_impl::clipboard_tests::clipboard_graphics_round_trip_preserves_typed_objects", "--nocapture", "--test-threads=1"])
                    .env(CHILD, format.to_string()).output().expect("start isolated graphics clipboard test");
                if !output.status.success() {
                    failures.push(format!("format {format}: {}\n{}\n{}", output.status,
                        String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr)));
                }
            }
            assert!(failures.is_empty(), "{}", failures.join("\n"));
            return;
        };
        let format = format.to_str().unwrap().parse::<u32>().unwrap();
        private_clipboard();
        assert_plain_delete_invalidates_typed_read(format);
        let custom = unsafe { RegisterClipboardFormatW(w!("WritePilotClipboardGraphicsData")) };
        assert_ne!(custom, 0);
        let owner = OpenClipboardOwner::open().unwrap();
        unsafe { EmptyClipboard() }.unwrap();
        set_clipboard_data(CF_UNICODETEXT_VALUE, &wide_clipboard("original\n😀")).unwrap();
        set_clipboard_data(custom, &[0, 0xff, 7, 42]).unwrap();
        let graphic = make_graphic(format);
        unsafe { SetClipboardData(format, Some(graphic)) }.unwrap();
        owner.close().unwrap();
        let original = graphic_bytes(format);

        // EmptyClipboard destroys the original graphic: a shallow handle or METAFILEPICT
        // byte copy cannot pass the read after restoration.
        let saved = replace_clipboard("temporary paste").expect("snapshot all graphic formats safely");
        assert_eq!(text(), "temporary paste");
        restore_clipboard(saved);
        assert_eq!(text(), "original\r\n😀");
        assert_eq!(&read_format(custom)[..4], &[0, 0xff, 7, 42]);
        assert_eq!(graphic_bytes(format), original);

        // A failed publication retains ownership; Drop must free the independent GDI copy.
        let owner = OpenClipboardOwner::open().unwrap();
        let source = unsafe { GetClipboardData(format) }.unwrap();
        let mut duplicate = ClipboardKind::for_format(format).unwrap().duplicate(source, format).unwrap();
        owner.close().unwrap();
        let gdi = match &duplicate {
            OwnedClipboardData::Metafile { metafile, .. } => HGDIOBJ(metafile.0),
            _ => HGDIOBJ(duplicate.handle().0),
        };
        assert_ne!(graphic_read_size(format, gdi), 0);
        assert!(duplicate.publish(format).is_err(), "publishing without OpenClipboard must fail");
        assert_ne!(graphic_read_size(format, gdi), 0, "failed publication must retain the owned resource");
        drop(duplicate);
        assert_eq!(graphic_read_size(format, gdi), 0, "failed publication must free its owned graphic");
        assert_eq!(graphic_bytes(format), original, "never free the borrowed clipboard original");

        let saved = replace_clipboard("stale temporary paste").unwrap();
        let (_, graphic) = saved.formats.iter().find(|(id, _)| *id == format).unwrap();
        let gdi = match graphic {
            OwnedClipboardData::Metafile { metafile, .. } => HGDIOBJ(metafile.0),
            _ => HGDIOBJ(graphic.handle().0),
        };
        assert_ne!(graphic_read_size(format, gdi), 0);
        seed("a newer copy wins", None);
        restore_clipboard(saved);
        assert_eq!(text(), "a newer copy wins");
        assert_eq!(graphic_read_size(format, gdi), 0, "a stale snapshot must release its owned graphic");
    }

    #[test]
    fn clipboard_snapshot_failure_preserves_all_original_formats() {
        const CHILD: &str = "WRITEPILOT_CLIPBOARD_FAILURE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "windows_impl::clipboard_tests::clipboard_snapshot_failure_preserves_all_original_formats", "--nocapture", "--test-threads=1"])
                .env(CHILD, "1").output().expect("start isolated clipboard failure test");
            assert!(output.status.success(), "{}\n{}\n{}", output.status,
                String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            return;
        }
        private_clipboard();
        for format in 0x300..=0x3ff {
            assert!(ClipboardKind::for_format(format).is_err(), "format {format} requires owner-managed cleanup");
        }
        let registered = unsafe { RegisterClipboardFormatW(w!("WritePilotUnrenderedTestFormat")) };
        assert_ne!(registered, 0);
        for format in [0x200, 0x2ff, 0x300, 0x321, 0x3ff, 128, registered] {
            let mut owner = OpenClipboardOwner::open().unwrap();
            unsafe { EmptyClipboard() }.unwrap();
            set_clipboard_data(CF_UNICODETEXT_VALUE, &wide_clipboard("preserve this text")).unwrap();
            let owner_memory = if (0x200..=0x3ff).contains(&format) {
                set_clipboard_data(format, &[1, 2, 3, 4]).unwrap();
                Some(HGLOBAL(unsafe { GetClipboardData(format) }.unwrap().0))
            } else {
                // An owner-display marker and a provider which never renders its registered
                // format both require refusal. Keep this owner alive through the attempt.
                let _ = unsafe { SetClipboardData(format, None) };
                assert!(unsafe { windows::Win32::System::DataExchange::IsClipboardFormatAvailable(format) }.is_ok());
                None
            };
            owner.close_keep_owner().unwrap();
            let sequence = unsafe { GetClipboardSequenceNumber() };
            assert!(replace_clipboard("must not be installed").is_err(), "format {format} must refuse the whole snapshot");
            assert_eq!(unsafe { GetClipboardSequenceNumber() }, sequence, "no EmptyClipboard after a snapshot failure");
            assert_eq!(text(), "preserve this text");
            assert!(unsafe { windows::Win32::System::DataExchange::IsClipboardFormatAvailable(format) }.is_ok());
            if let Some(memory) = owner_memory {
                assert_eq!(&read_format(format)[..4], &[1, 2, 3, 4]);
                let locked = OpenClipboardOwner::open().unwrap();
                assert_eq!(unsafe { GetClipboardData(format) }.unwrap(), HANDLE(memory.0),
                    "refusal must retain the seed owner's original handle");
                locked.close().unwrap();
            }
            let cleanup = OpenClipboardOwner::open().unwrap();
            unsafe { EmptyClipboard() }.unwrap();
            // CF_PRIVATE/CF_GDIOBJ resources belong to the seed owner, never to the snapshot.
            if let Some(memory) = owner_memory {
                // windows 0.62 interprets GlobalFree's successful NULL as Err(HRESULT0).
                // Check last-error separately instead of unwrapping that inverted binding.
                unsafe { SetLastError(ERROR_SUCCESS); let _ = GlobalFree(Some(memory)); }
                assert_eq!(unsafe { GetLastError() }, ERROR_SUCCESS);
            }
            cleanup.close().unwrap();
        }
    }

    #[test]
    fn clipboard_round_trip_uses_a_real_owner_and_preserves_formats() {
        const CHILD: &str = "WRITEPILOT_CLIPBOARD_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "windows_impl::clipboard_tests::clipboard_round_trip_uses_a_real_owner_and_preserves_formats", "--nocapture", "--test-threads=1"])
                .env(CHILD, "1").output().expect("start the isolated clipboard test");
            assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            return;
        }
        private_clipboard();
        let owner = OpenClipboardOwner::open().unwrap();
        unsafe { EmptyClipboard() }.unwrap();
        assert_eq!(unsafe { GetClipboardOwner() }.expect("clipboard must have a window owner"), owner.hwnd);
        owner.close().unwrap();
        let extra = unsafe { RegisterClipboardFormatW(w!("WritePilotClipboardTestData")) };
        assert_ne!(extra, 0);
        seed("original\nстрока", Some((extra, &[9, 8, 7, 6])));

        // The published sequence must include changes made when the clipboard closes.
        let saved = replace_clipboard("replacement\n😀").expect("write the replacement clipboard");
        assert_eq!(saved.sequence, unsafe { GetClipboardSequenceNumber() });
        assert_eq!(text(), "replacement\r\n😀");
        for name in ["CanIncludeInClipboardHistory", "CanUploadToCloudClipboard"] {
            let format = unsafe { RegisterClipboardFormatW(&HSTRING::from(name)) };
            assert_eq!(&read_format(format)[..4], &[0, 0, 0, 0]);
        }
        restore_clipboard(saved);
        assert_eq!(text(), "original\r\nстрока");
        assert_eq!(&read_format(extra)[..4], &[9, 8, 7, 6]);

        let saved = replace_clipboard("older replacement").unwrap();
        seed("newer clipboard", None);
        restore_clipboard(saved);
        assert_eq!(text(), "newer clipboard");

        // Deterministic retry boundary: the first check passes, another writer changes the
        // real clipboard, then the production restore body receives the acquired lock.
        let mut saved = replace_clipboard("pending restore").unwrap();
        assert!(should_restore_clipboard(unsafe { GetClipboardSequenceNumber() }, saved.sequence));
        seed("copied while waiting for the lock", None);
        let owner = OpenClipboardOwner::open().unwrap();
        restore_clipboard_while_open(&mut saved, &owner).unwrap();
        owner.close().unwrap();
        assert_eq!(text(), "copied while waiting for the lock");

        copy_text("explicit copy\n😀").expect("Copy writes through the same owner mechanism");
        assert_eq!(text(), "explicit copy\n😀");

        // Another copy after closing must not be mistaken for our publication's sequence.
        let mut owner = OpenClipboardOwner::open().unwrap();
        unsafe { EmptyClipboard() }.unwrap();
        set_clipboard_data(CF_UNICODETEXT_VALUE, &wide_clipboard("published by this owner")).unwrap();
        owner.close_keep_owner().unwrap();
        assert_eq!(owner.published_sequence().unwrap(), unsafe { GetClipboardSequenceNumber() });
        seed("a different owner copied after close", None);
        assert!(owner.published_sequence().is_err());
        drop(owner);
        assert_eq!(text(), "a different owner copied after close");

        // Exercise the real clipboard failure boundary: a different thread holds it open
        // throughout all retries. No input (including a typed fallback) may be attempted.
        std::thread::scope(|scope| {
            let (locked_tx, locked_rx) = std::sync::mpsc::sync_channel(0);
            let (release_tx, release_rx) = std::sync::mpsc::sync_channel(0);
            let holder = scope.spawn(move || {
                unsafe { OpenClipboard(None) }.unwrap();
                locked_tx.send(()).unwrap();
                let _ = release_rx.recv();
                unsafe { CloseClipboard() }.unwrap();
            });
            locked_rx.recv().unwrap();
            let mut input_attempted = false;
            let result = paste_rewrite("whole replacement", || {
                input_attempted = true;
                Ok(())
            });
            release_tx.send(()).unwrap();
            holder.join().unwrap();
            assert!(!input_attempted, "clipboard failure must refuse before sending any input");
            match result {
                Err(Refusal::InputFailed(reason)) => assert!(reason.contains("OpenClipboard")),
                _ => panic!("a busy clipboard must leave the variant available for Copy"),
            }
        });
        assert_eq!(text(), "a different owner copied after close");
    }
}
