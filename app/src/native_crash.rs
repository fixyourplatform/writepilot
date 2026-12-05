//! Allocation-free local records for native heap corruption and Rust panics.
//! Never copy panic payloads, source paths, registers, stack memory or exception parameters.
use std::{ffi::c_void, fmt::Write, os::windows::io::IntoRawHandle, path::Path,
    sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, AtomicU64, Ordering}};
use windows::Win32::{Foundation::HANDLE, System::{Diagnostics::Debug::{
    AddVectoredExceptionHandler, EXCEPTION_POINTERS, RtlCaptureStackBackTrace},
    LibraryLoader::GetModuleHandleW, SystemInformation::GetSystemTimeAsFileTime,
    Threading::{GetCurrentProcessId, GetCurrentThreadId}}};

static FILE: AtomicIsize = AtomicIsize::new(0);
static RECORDING: AtomicBool = AtomicBool::new(false);
static PANIC_RECORDING: AtomicBool = AtomicBool::new(false);
static EXIT_INTENT: AtomicU64 = AtomicU64::new(0);
static EXIT_RECORDED: AtomicBool = AtomicBool::new(false);
static STAGE: AtomicU8 = AtomicU8::new(0);
static MODULE_BASES: std::sync::Mutex<[usize; 9]> = std::sync::Mutex::new([0; 9]);

// Raw WriteFile keeps error formatting/allocation out of the exception path.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn WriteFile(file: HANDLE, bytes: *const u8, length: u32, written: *mut u32, overlapped: *mut c_void) -> i32;
}

struct Record { bytes: [u8; 8192], len: usize }
impl Record {
    fn new() -> Self { Self { bytes: [0; 8192], len: 0 } }
    fn send(&self) {
        let file = FILE.load(Ordering::Relaxed);
        if file == 0 { return; }
        let mut written = 0;
        // One bounded append on a handle opened during healthy startup.
        unsafe { WriteFile(HANDLE(file as *mut c_void), self.bytes.as_ptr(), self.len as u32, &mut written, std::ptr::null_mut()); }
    }
}
impl std::fmt::Write for Record {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        if text.len() > self.bytes.len() - self.len { return Err(std::fmt::Error); }
        self.bytes[self.len..self.len + text.len()].copy_from_slice(text.as_bytes());
        self.len += text.len();
        Ok(())
    }
}

unsafe extern "system" fn exception(info: *mut EXCEPTION_POINTERS) -> i32 {
    if info.is_null() { return 0; }
    let record = unsafe { (*info).ExceptionRecord };
    if record.is_null() || unsafe { (*record).ExceptionCode.0 as u32 } != 0xc0000374
        || RECORDING.swap(true, Ordering::Relaxed) { return 0; }
    let mut frames = [std::ptr::null_mut(); 64];
    let count = unsafe { RtlCaptureStackBackTrace(0, &mut frames, None) } as usize;
    let time = unsafe { GetSystemTimeAsFileTime() };
    let unix_ms = (((time.dwHighDateTime as u64) << 32) | time.dwLowDateTime as u64)
        .saturating_sub(116_444_736_000_000_000) / 10_000;
    let mut out = Record::new();
    let _ = write!(out, "{{\"event\":\"native_heap_crash\",\"unix_ms\":{unix_ms},\"thread\":{},\"stage\":{},\"exception_code\":3221226356,\"instruction\":{},\"frames\":[",
        unsafe { GetCurrentThreadId() }, STAGE.load(Ordering::Relaxed), unsafe { (*record).ExceptionAddress as usize });
    for (index, frame) in frames[..count.min(frames.len())].iter().enumerate() {
        let _ = write!(out, "{}{}", if index == 0 { "" } else { "," }, *frame as usize);
    }
    let _ = out.write_str("]}\n");
    out.send();
    // Never swallow/recover from heap corruption; Windows retains its normal crash behavior.
    0
}

fn rust_panic() {
    if PANIC_RECORDING.swap(true, Ordering::Relaxed) { return; }
    let mut frames = [std::ptr::null_mut(); 64];
    let count = unsafe { RtlCaptureStackBackTrace(0, &mut frames, None) } as usize;
    let time = unsafe { GetSystemTimeAsFileTime() };
    let unix_ms = (((time.dwHighDateTime as u64) << 32) | time.dwLowDateTime as u64)
        .saturating_sub(116_444_736_000_000_000) / 10_000;
    let mut out = Record::new();
    let _ = write!(out, "{{\"event\":\"rust_panic\",\"unix_ms\":{unix_ms},\"process\":{},\"thread\":{},\"stage\":{},\"frames\":[",
        unsafe { GetCurrentProcessId() }, unsafe { GetCurrentThreadId() }, STAGE.load(Ordering::Relaxed));
    for (index, frame) in frames[..count.min(frames.len())].iter().enumerate() {
        let _ = write!(out, "{}{}", if index == 0 { "" } else { "," }, *frame as usize);
    }
    let _ = out.write_str("]}\n");
    out.send();
    // A dependency may catch an unwinding panic in a debug build. Later panics
    // must remain observable; this is an occurrence record, not proof of an exit.
    PANIC_RECORDING.store(false, Ordering::Relaxed);
}

/// Only the application's explicit exit actions may name a reason.
#[derive(Clone, Copy)]
#[repr(u8)]
pub enum ExitReason { Tray = 1, Update = 2 }

/// Keep the first explicit intent together with its code in one atomic value.
pub fn exit_intent(reason: ExitReason, code: i32) {
    let value = (1u64 << 63) | ((reason as u64) << 32) | u64::from(code as u32);
    let _ = EXIT_INTENT.compare_exchange(0, value, Ordering::Relaxed, Ordering::Relaxed);
}

/// The host reports the actual requested code, including exits without a known action.
pub fn exit_requested(code: i32) {
    let mut previous = EXIT_INTENT.load(Ordering::Relaxed);
    loop {
        let value = (previous & !u64::from(u32::MAX)) | (1u64 << 63) | u64::from(code as u32);
        match EXIT_INTENT.compare_exchange_weak(previous, value, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(current) => previous = current,
        }
    }
}

/// An observed orderly exit of the host loop, not evidence about unobserved termination.
pub fn normal_exit() {
    if EXIT_RECORDED.swap(true, Ordering::Relaxed) { return; }
    let intent = EXIT_INTENT.load(Ordering::Relaxed);
    let reason = match (intent >> 32) as u8 { 1 => "tray", 2 => "update", _ => "unknown" };
    let time = unsafe { GetSystemTimeAsFileTime() };
    let unix_ms = (((time.dwHighDateTime as u64) << 32) | time.dwLowDateTime as u64)
        .saturating_sub(116_444_736_000_000_000) / 10_000;
    let mut out = Record::new();
    let _ = write!(out, "{{\"event\":\"normal_exit\",\"unix_ms\":{unix_ms},\"process\":{},\"thread\":{},\"reason\":\"{reason}\",\"code\":",
        unsafe { GetCurrentProcessId() }, unsafe { GetCurrentThreadId() });
    if intent == 0 { let _ = out.write_str("null"); }
    else { let _ = write!(out, "{}", intent as u32 as i32); }
    let _ = out.write_str("}\n");
    out.send();
}

pub fn install(local: &Path) -> std::io::Result<()> {
    let dir = local.join("logs");
    std::fs::create_dir_all(&dir)?;
    let file = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("native-crash.log"))?;
    let raw = file.into_raw_handle() as isize;
    if FILE.compare_exchange(0, raw, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        // install runs once; do not replace a handle while an exception might use it.
        unsafe { windows::Win32::Foundation::CloseHandle(HANDLE(raw as *mut c_void)).ok(); }
        return Ok(());
    }
    let mut warm = [std::ptr::null_mut(); 2];
    unsafe { RtlCaptureStackBackTrace(0, &mut warm, None); }
    // The Windows subsystem has no useful stderr, and release uses panic=abort.
    // Do not chain the default hook: its payload can contain the user's text.
    std::panic::set_hook(Box::new(|_| rust_panic()));
    if unsafe { AddVectoredExceptionHandler(1, Some(exception)) }.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    writepilot_replace::observe_native_edits(stage);
    stage(writepilot_replace::NativeEditStage::Idle);
    Ok(())
}

fn stage(stage: writepilot_replace::NativeEditStage) {
    STAGE.store(stage as u8, Ordering::Relaxed);
    // Normal execution only: resolve fixed module names before a failure. A stack
    // can then be decoded from bases/offsets without loader calls in the handler.
    if !matches!(stage, writepilot_replace::NativeEditStage::Capture
        | writepilot_replace::NativeEditStage::AcceptancePreflight | writepilot_replace::NativeEditStage::Idle) { return; }
    use windows::core::{w, PCWSTR};
    let names = [("writepilot.exe", PCWSTR::null()), ("UIAutomationCore.dll", w!("UIAutomationCore.dll")),
        ("oleaut32.dll", w!("oleaut32.dll")), ("combase.dll", w!("combase.dll")),
        ("ntdll.dll", w!("ntdll.dll")), ("user32.dll", w!("user32.dll")),
        ("ucrtbase.dll", w!("ucrtbase.dll")), ("kernelbase.dll", w!("kernelbase.dll")), ("oleacc.dll", w!("oleacc.dll"))];
    let bases = names.map(|(_, wide)| unsafe { GetModuleHandleW(wide) }.map_or(0, |m|m.0 as usize));
    let mut previous = MODULE_BASES.lock().unwrap_or_else(|e|e.into_inner());
    if *previous == bases { return; }
    *previous = bases;
    let modules: Vec<_> = names.iter().zip(bases).filter(|(_,base)|*base != 0)
        .map(|((name,_),base)|serde_json::json!({"name":name,"base":base})).collect();
    let line = serde_json::json!({"event":"native_modules", "stage":stage as u8,
        "version":option_env!("WRITEPILOT_VERSION").unwrap_or("development"),"modules":modules});
    let mut out = Record::new();
    let _ = writeln!(out, "{line}");
    out.send();
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn orderly_exit_records_only_a_closed_reason_and_observed_code_once() {
        const CHILD: &str = "WRITEPILOT_NORMAL_EXIT_TEST";
        const MODE: &str = "WRITEPILOT_NORMAL_EXIT_MODE";
        if let Some(local) = std::env::var_os(CHILD) {
            install(Path::new(&local)).unwrap();
            let code = match std::env::var(MODE).unwrap().as_str() {
                "tray" => {
                    exit_intent(ExitReason::Tray, 0);
                    exit_intent(ExitReason::Update, 7); // a later action cannot change the first reason
                    exit_requested(0);
                    0
                }
                "update" => { exit_intent(ExitReason::Update, 0); exit_requested(0); 0 }
                "unknown" => { exit_requested(19); 19 }
                "no_code" => 0,
                _ => unreachable!("test controls its own child mode"),
            };
            normal_exit();
            normal_exit();
            std::process::exit(code);
        }
        for (mode, reason, code) in [("tray", "tray", Some(0)), ("update", "update", Some(0)),
            ("unknown", "unknown", Some(19)), ("no_code", "unknown", None)] {
            let local = std::env::temp_dir().join(format!("writepilot-normal-exit-{}-{mode}-{}",
                std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
            std::fs::create_dir(&local).unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "native_crash::tests::orderly_exit_records_only_a_closed_reason_and_observed_code_once", "--nocapture"])
                .env(CHILD, &local).env(MODE, mode)
                .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
                .spawn().unwrap();
            let pid = child.id();
            let started = std::time::Instant::now();
            let status = loop {
                if let Some(status) = child.try_wait().unwrap() { break status; }
                if started.elapsed() > std::time::Duration::from_secs(20) {
                    child.kill().ok(); child.wait().ok(); panic!("normal exit child exceeded 20 seconds");
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            };
            assert_eq!(status.code(), Some(code.unwrap_or(0)));
            let path = local.join("logs/native-crash.log");
            let log = std::fs::read_to_string(&path).unwrap();
            let records: Vec<serde_json::Value> = log.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
            let exits: Vec<_> = records.iter().filter(|record| record["event"] == "normal_exit").collect();
            assert_eq!(exits.len(), 1);
            let exit = exits[0];
            assert_eq!(exit["process"], pid);
            assert_eq!(exit["reason"], reason);
            assert_eq!(exit["code"].as_i64(), code.map(i64::from));
            let mut keys: Vec<_> = exit.as_object().unwrap().keys().map(String::as_str).collect();
            keys.sort_unstable();
            assert_eq!(keys, ["code", "event", "process", "reason", "thread", "unix_ms"]);
            std::fs::remove_file(path).unwrap();
            std::fs::remove_dir(local.join("logs")).unwrap();
            std::fs::remove_dir(local).unwrap();
        }
    }

    #[test]
    fn records_a_rust_panic_without_its_private_payload() {
        const CHILD: &str = "WRITEPILOT_RUST_PANIC_TEST";
        const PRIVATE: &str = "PRIVATE-PANIC-PAYLOAD-c17d683f9e704a0e";
        if let Some(local) = std::env::var_os(CHILD) {
            install(Path::new(&local)).unwrap();
            stage(writepilot_replace::NativeEditStage::Snapshot);
            panic!("{PRIVATE}");
        }
        let local = std::env::temp_dir().join(format!("writepilot-rust-panic-{}-{}",
            std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir(&local).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "native_crash::tests::records_a_rust_panic_without_its_private_payload", "--nocapture"])
            .env(CHILD, &local)
            .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null())
            .spawn().unwrap();
        let pid = child.id();
        let started = std::time::Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() { break status; }
            if started.elapsed() > std::time::Duration::from_secs(20) {
                child.kill().ok(); child.wait().ok(); panic!("Rust panic child exceeded 20 seconds");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert!(!status.success(), "the synthetic panic must end the child unsuccessfully");
        let path = local.join("logs/native-crash.log");
        let log = std::fs::read_to_string(&path).unwrap();
        assert!(!log.contains(PRIVATE));
        let records: Vec<serde_json::Value> = log.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        let panic = records.iter().find(|record| record["event"] == "rust_panic").expect("Rust panic was not recorded");
        assert_eq!(panic["process"], pid);
        assert_eq!(panic["stage"], 3);
        assert!(panic["unix_ms"].as_u64().unwrap() > 0);
        assert!(panic["thread"].as_u64().unwrap() > 0);
        let frames = panic["frames"].as_array().unwrap();
        assert!((4..=64).contains(&frames.len()));
        assert!(frames.iter().all(|frame| frame.as_u64().is_some_and(|address| address > 0)));
        let mut keys: Vec<_> = panic.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["event", "frames", "process", "stage", "thread", "unix_ms"]);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(local.join("logs")).unwrap();
        std::fs::remove_dir(local).unwrap();
    }

    #[test]
    fn records_real_heap_failure_before_process_termination() {
        const CHILD: &str = "WRITEPILOT_NATIVE_CRASH_TEST";
        if let Some(local) = std::env::var_os(CHILD) {
            use windows::Win32::System::Memory::{GetProcessHeap, HeapAlloc, HeapFree, HEAP_FLAGS};
            install(Path::new(&local)).unwrap();
            stage(writepilot_replace::NativeEditStage::Snapshot);
            unsafe {
                windows::Win32::System::Diagnostics::Debug::SetErrorMode(
                    windows::Win32::System::Diagnostics::Debug::SEM_NOGPFAULTERRORBOX);
                let heap = GetProcessHeap().unwrap();
                let block = HeapAlloc(heap, HEAP_FLAGS(0), 1500);
                assert!(!block.is_null());
                HeapFree(heap, HEAP_FLAGS(0), Some(block)).unwrap();
                // Deliberate double-free is confined to a disposable child, synthetic memory only.
                let _ = HeapFree(heap, HEAP_FLAGS(0), Some(block));
            }
            panic!("the heap allocator did not report the synthetic double-free");
        }
        let local = std::env::temp_dir().join(format!("writepilot-native-crash-{}",std::process::id()));
        std::fs::create_dir_all(&local).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact","native_crash::tests::records_real_heap_failure_before_process_termination","--nocapture"])
            .env(CHILD,&local).spawn().unwrap();
        let started = std::time::Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() { break status; }
            if started.elapsed() > std::time::Duration::from_secs(20) {
                child.kill().ok(); child.wait().ok(); panic!("native crash child exceeded 20 seconds");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert_eq!(status.code().map(|v|v as u32),Some(0xc0000374));
        let path = local.join("logs/native-crash.log");
        let log = std::fs::read_to_string(&path).unwrap();
        let records: Vec<serde_json::Value> = log.lines().map(|l|serde_json::from_str(l).unwrap()).collect();
        let crash = records.iter().find(|r|r["event"]=="native_heap_crash").unwrap();
        assert_eq!(crash["stage"],3);
        assert_eq!(crash["exception_code"],0xc0000374u32);
        assert!(crash["frames"].as_array().unwrap().len()>3);
        assert!(crash["instruction"].as_u64().unwrap()>0);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(local.join("logs")).unwrap();
        std::fs::remove_dir(local).unwrap();
    }
}
