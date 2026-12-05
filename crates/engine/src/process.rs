//! Windows plumbing of the worker process: two anonymous pipes created
//! by the client and inherited by the worker (no name, so no other process can connect to them), inheritance limited
//! to exactly those handles, and a job object that terminates the worker when the client goes away. Every other engine
//! process this program starts (the bundle probes, [`adopt_suspended`]) goes into such a job too.

use std::ffi::c_void;
use std::fs::File;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;

use windows::Win32::Foundation::{CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};
use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
    GetExitCodeProcess, INFINITE, OpenProcess, OpenThread, PROCESS_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject,
};
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::core::{HSTRING, PCWSTR, PWSTR};

/// Held by every process start of this program, from the creation of inheritable handles until the parent's copies
/// of them are closed: a process started at the same time through `std::process::Command` (which lets the child
/// inherit every inheritable handle) would otherwise inherit the worker's pipe ends and keep them open. Every start in
/// this crate takes it ([`spawn_worker`], `probe::run_with_timeout`).
pub static SPAWN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Takes [`SPAWN_LOCK`]; a panic while it was held does not make it unusable.
pub fn spawn_lock() -> std::sync::MutexGuard<'static, ()> {
    SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// An owned kernel handle, closed on drop.
pub struct Handle(HANDLE);

// SAFETY: a kernel handle value may be used from any thread; ownership is unique to this wrapper.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}

impl Handle {
    pub fn raw(&self) -> HANDLE {
        self.0
    }

    /// Gives up ownership without closing.
    fn into_raw(self) -> HANDLE {
        let h = self.0;
        std::mem::forget(self);
        h
    }

    /// A `File` owning the handle (pipe ends are read and written through std).
    pub fn into_file(self) -> File {
        // SAFETY: the handle is a valid pipe end owned by this wrapper; File takes over closing it.
        unsafe { File::from_raw_handle(self.into_raw().0) }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: the handle is owned by this wrapper and closed exactly once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

/// A job object whose processes are terminated when its last handle closes (the client process ends in any way).
pub fn kill_on_close_job() -> Result<Handle, String> {
    // SAFETY: anonymous job object with default security; the handle is owned by the returned wrapper.
    let job = Handle(unsafe { CreateJobObjectW(None, PCWSTR::null()) }.map_err(|e| format!("CreateJobObjectW: {e}"))?);
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: the information struct matches the information class and outlives the call.
    unsafe {
        SetInformationJobObject(
            job.raw(),
            JobObjectExtendedLimitInformation,
            &info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION as *const c_void,
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    }
    .map_err(|e| format!("SetInformationJobObject: {e}"))?;
    Ok(job)
}

/// Puts a process that `std::process::Command` started with `CREATE_SUSPENDED` into `job` and only then lets it run,
/// so it never runs outside the job: when this process ends in any way, the job ends it too. `std`
/// keeps the handle of the first thread to itself, so the threads of the process are found in a snapshot; a process
/// created suspended has only that one. On an error the caller terminates the child.
pub fn adopt_suspended(job: &Handle, child: &std::process::Child) -> Result<(), String> {
    let process = HANDLE(child.as_raw_handle());
    // SAFETY: both handles are valid: the job is owned by the caller, the process handle by `child`, alive for the call.
    unsafe { AssignProcessToJobObject(job.raw(), process) }.map_err(|e| format!("AssignProcessToJobObject: {e}"))?;
    let pid = child.id();
    // SAFETY: the snapshot and thread handles are owned by wrappers and closed on drop; the entry is a local of the
    // size it declares.
    unsafe {
        let snap = Handle(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0).map_err(|e| format!("thread snapshot: {e}"))?);
        let mut entry = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut more = Thread32First(snap.raw(), &mut entry).is_ok();
        let mut resumed = 0;
        while more {
            if entry.th32OwnerProcessID == pid {
                let thread = Handle(OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID).map_err(|e| format!("OpenThread: {e}"))?);
                if ResumeThread(thread.raw()) == u32::MAX {
                    return Err(format!("ResumeThread: {}", windows::core::Error::from_thread()));
                }
                resumed += 1;
            }
            more = Thread32Next(snap.raw(), &mut entry).is_ok();
        }
        if resumed == 0 { Err(format!("process {pid} has no thread to resume")) } else { Ok(()) }
    }
}

/// An anonymous pipe: (read end, write end), both inheritable; the caller makes its own end non-inheritable.
fn pipe() -> Result<(Handle, Handle), String> {
    let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: std::ptr::null_mut(), bInheritHandle: true.into() };
    let (mut r, mut w) = (HANDLE::default(), HANDLE::default());
    // SAFETY: out-pointers to local handles; 64 KiB buffer, more than any single message.
    unsafe { CreatePipe(&mut r, &mut w, Some(&sa), 1 << 16) }.map_err(|e| format!("CreatePipe: {e}"))?;
    Ok((Handle(r), Handle(w)))
}

fn not_inherited(h: &Handle) -> Result<(), String> {
    // SAFETY: valid handle owned by the caller.
    unsafe { SetHandleInformation(h.raw(), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) }.map_err(|e| format!("SetHandleInformation: {e}"))
}

/// An inheritable duplicate of this process's stderr, if it has one, so the worker's notes land in the same place.
fn inheritable_stderr() -> Option<Handle> {
    // SAFETY: GetStdHandle has no preconditions; DuplicateHandle writes the new handle to a local.
    unsafe {
        let err = GetStdHandle(STD_ERROR_HANDLE).ok()?;
        if err.is_invalid() || err.0.is_null() {
            return None;
        }
        let mut dup = HANDLE::default();
        DuplicateHandle(GetCurrentProcess(), err, GetCurrentProcess(), &mut dup, 0, true, DUPLICATE_SAME_ACCESS).ok()?;
        Some(Handle(dup))
    }
}

/// Quotes one argument for the command line of a Windows program using the C runtime's parsing rules.
pub fn quote_arg(arg: &str, out: &mut String) {
    let wide: Vec<u16> = arg.encode_utf16().collect();
    let mut quoted = Vec::with_capacity(wide.len() + 2);
    quote_arg_wide(&wide, &mut quoted);
    // only ASCII units are added, between whole characters: the result is as valid as the argument
    out.push_str(&String::from_utf16_lossy(&quoted));
}

/// [`quote_arg`] over UTF-16 units, for an argument taken from an `OsStr` (`encode_wide`): a Windows path may hold
/// units that are not Unicode (an unpaired surrogate), and they pass through unchanged.
pub fn quote_arg_wide(arg: &[u16], out: &mut Vec<u16>) {
    const BACKSLASH: u16 = b'\\' as u16;
    const QUOTE: u16 = b'"' as u16;
    if !arg.is_empty() && !arg.iter().any(|&u| matches!(u, 0x20 | 0x09 | 0x0A | 0x0B | QUOTE)) {
        out.extend_from_slice(arg);
        return;
    }
    out.push(QUOTE);
    let mut backslashes = 0;
    for &u in arg {
        if u == BACKSLASH {
            backslashes += 1;
            continue;
        }
        let run = if u == QUOTE { backslashes * 2 + 1 } else { backslashes };
        out.extend(std::iter::repeat_n(BACKSLASH, run));
        out.push(u);
        backslashes = 0;
    }
    out.extend(std::iter::repeat_n(BACKSLASH, backslashes * 2));
    out.push(QUOTE);
}

/// A started worker process with the client's ends of its two pipes.
pub struct Spawned {
    pub process: Handle,
    pub pid: u32,
    /// Client writes requests here.
    pub to_worker: File,
    /// Client reads the worker's messages here.
    pub from_worker: File,
}

/// Starts `exe` with `args` after the two pipe handles (`worker --pipe-in H --pipe-out H args...`), with only those
/// handles (and stderr) inherited, inside `job`. The process is created suspended and resumed after it is in the job,
/// so it never runs outside it.
pub fn spawn_worker(exe: &Path, args: &[String], job: &Handle) -> Result<Spawned, String> {
    // Declared first, dropped last: the worker's inheritable ends below are closed before it is released.
    let _spawning = spawn_lock();
    let (worker_in, to_worker) = pipe()?;
    let (from_worker, worker_out) = pipe()?;
    not_inherited(&to_worker)?;
    not_inherited(&from_worker)?;
    let err = inheritable_stderr();

    let mut cmd = String::new();
    quote_arg(&exe.to_string_lossy(), &mut cmd);
    let mut all = vec![
        "worker".to_string(),
        "--pipe-in".to_string(),
        (worker_in.raw().0 as usize).to_string(),
        "--pipe-out".to_string(),
        (worker_out.raw().0 as usize).to_string(),
    ];
    all.extend(args.iter().cloned());
    for a in &all {
        cmd.push(' ');
        quote_arg(a, &mut cmd);
    }
    let mut wide: Vec<u16> = cmd.encode_utf16().chain(Some(0)).collect();

    let mut inherit = vec![worker_in.raw(), worker_out.raw()];
    inherit.extend(err.as_ref().map(Handle::raw));

    // SAFETY: the attribute list buffer is sized by the first call, initialised, used for CreateProcessW while the
    // handle array and the buffer are alive, and deleted afterwards; all out-pointers are locals.
    unsafe {
        let mut size = 0usize;
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
        let mut buf = vec![0u8; size];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(buf.as_mut_ptr() as *mut c_void);
        InitializeProcThreadAttributeList(Some(list), 1, None, &mut size).map_err(|e| format!("InitializeProcThreadAttributeList: {e}"))?;
        let updated = UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            Some(inherit.as_ptr() as *const c_void),
            std::mem::size_of_val(inherit.as_slice()),
            None,
            None,
        );
        if let Err(e) = updated {
            DeleteProcThreadAttributeList(list);
            return Err(format!("UpdateProcThreadAttribute: {e}"));
        }
        let mut si = STARTUPINFOEXW::default();
        si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdError = err.as_ref().map(Handle::raw).unwrap_or_default();
        si.lpAttributeList = list;
        let mut pi = PROCESS_INFORMATION::default();
        let created = CreateProcessW(
            &HSTRING::from(exe.as_os_str()),
            Some(PWSTR(wide.as_mut_ptr())),
            None,
            None,
            true,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | CREATE_NO_WINDOW,
            None,
            PCWSTR::null(),
            &si.StartupInfo,
            &mut pi,
        );
        DeleteProcThreadAttributeList(list);
        created.map_err(|e| format!("CreateProcessW({}): {e}", exe.display()))?;
        let process = Handle(pi.hProcess);
        let thread = Handle(pi.hThread);
        if let Err(e) = AssignProcessToJobObject(job.raw(), process.raw()) {
            let _ = TerminateProcess(process.raw(), 1);
            return Err(format!("AssignProcessToJobObject: {e}"));
        }
        if ResumeThread(thread.raw()) == u32::MAX {
            let e = windows::core::Error::from_thread();
            let _ = TerminateProcess(process.raw(), 1);
            return Err(format!("ResumeThread: {e}"));
        }
        // the worker's ends stay open only in the worker: when it dies, the client's read sees the end of data
        drop((worker_in, worker_out, err));
        Ok(Spawned { process, pid: pi.dwProcessId, to_worker: to_worker.into_file(), from_worker: from_worker.into_file() })
    }
}

/// Terminates a process (no error if it already ended).
pub fn terminate(process: &Handle) {
    // SAFETY: valid process handle; terminating an ended process only fails, which is fine here.
    let _ = unsafe { TerminateProcess(process.raw(), 1) };
}

/// Waits until the process ends and returns its exit code.
/// Terminates the process and waits up to `limit` for it to be gone, so its memory (video memory included) is free
/// before the next worker starts. `false` if it is still there after the limit (a driver call that does not return).
pub fn terminate_and_wait(process: &Handle, limit: std::time::Duration) -> bool {
    terminate(process);
    // SAFETY: valid process handle.
    unsafe { WaitForSingleObject(process.raw(), limit.as_millis().min(u128::from(u32::MAX - 1)) as u32) == WAIT_OBJECT_0 }
}

pub fn wait(process: &Handle) -> u32 {
    let mut code = 0u32;
    // SAFETY: valid process handle; the exit code is written to a local.
    unsafe {
        WaitForSingleObject(process.raw(), INFINITE);
        let _ = GetExitCodeProcess(process.raw(), &mut code);
    }
    code
}

/// Memory of a running process, bytes (`GetProcessMemoryInfo`): what the diagnostics screen and the engine
/// measurements report for the worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Memory {
    pub working_set: u64,
    pub peak_working_set: u64,
    /// Private committed memory ("commit size" in Task Manager).
    pub private: u64,
}

/// Memory of process `pid`; an error if the process does not exist or cannot be opened.
pub fn memory(pid: u32) -> Result<Memory, String> {
    // SAFETY: the handle is opened for querying only and closed by the wrapper; the counters are a local of the
    // size passed.
    unsafe {
        let h = Handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).map_err(|e| format!("process {pid}: {e}"))?);
        let mut c = PROCESS_MEMORY_COUNTERS_EX { cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32, ..Default::default() };
        if !K32GetProcessMemoryInfo(h.raw(), (&raw mut c).cast::<PROCESS_MEMORY_COUNTERS>(), c.cb).as_bool() {
            return Err(format!("memory of process {pid}: {}", windows::core::Error::from_thread()));
        }
        Ok(Memory { working_set: c.WorkingSetSize as u64, peak_working_set: c.PeakWorkingSetSize as u64, private: c.PrivateUsage as u64 })
    }
}

/// The pipe end the client passed to the worker as a number on its command line.
pub fn inherited_pipe(value: &str) -> Result<File, String> {
    let n: usize = value.parse().map_err(|_| format!("pipe handle {value:?} is not a number"))?;
    let h = HANDLE(n as *mut c_void);
    // SAFETY: GetFileType only inspects the handle; an invalid value yields FILE_TYPE_UNKNOWN.
    if unsafe { GetFileType(h) } != FILE_TYPE_PIPE {
        return Err(format!("handle {n} is not a pipe: the worker is started by the engine client, not by hand"));
    }
    Ok(Handle(h).into_file())
}

#[cfg(test)]
mod tests {
    use super::{memory, quote_arg, quote_arg_wide};

    #[test]
    fn memory_follows_an_allocation_and_refuses_a_missing_process() {
        let before = memory(std::process::id()).unwrap();
        assert!(before.working_set > 0 && before.peak_working_set >= before.working_set && before.private > 0, "{before:?}");
        let block = vec![1u8; 256 << 20];
        let after = memory(std::process::id()).unwrap();
        assert!(after.private >= before.private + (250 << 20), "{before:?} -> {after:?}");
        assert!(after.working_set >= before.working_set + (250 << 20), "touched pages are in the working set: {after:?}");
        drop(block);
        // process ids are multiples of 4; this one is never handed out
        assert!(memory(3).is_err());
    }

    fn q(a: &str) -> String {
        let mut s = String::new();
        quote_arg(a, &mut s);
        s
    }

    #[test]
    fn quoting_follows_the_c_runtime_rules() {
        assert_eq!(q("plain"), "plain");
        assert_eq!(q(""), "\"\"");
        assert_eq!(q(r"C:\my models\a.gguf"), r#""C:\my models\a.gguf""#);
        assert_eq!(q(r"C:\dir with space\"), r#""C:\dir with space\\""#);
        assert_eq!(q(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(q(r#"a\"b"#), r#""a\\\"b""#);
        assert_eq!(q(r"D:\no\space"), r"D:\no\space");
        assert_eq!(q(r"D:\Пилот 😀\"), r#""D:\Пилот 😀\\""#);
    }

    #[test]
    fn wide_quoting_keeps_units_that_are_not_unicode() {
        // `C:\A B\` + an unpaired high surrogate + `x`: quoted, the surrogate passes through unchanged
        let mut arg: Vec<u16> = r"C:\A B\".encode_utf16().collect();
        arg.extend([0xD800, u16::from(b'x')]);
        let mut out = Vec::new();
        quote_arg_wide(&arg, &mut out);
        let mut expected: Vec<u16> = r#""C:\A B\"#.encode_utf16().collect();
        expected.extend([0xD800, u16::from(b'x'), u16::from(b'"')]);
        assert_eq!(out, expected);
        let mut plain = Vec::new();
        quote_arg_wide(&[0xDC00, u16::from(b'a')], &mut plain);
        assert_eq!(plain, [0xDC00, u16::from(b'a')]);
    }
}
