//! Exactly two pipe handles, a breakaway guardian, and no user text in argv/env.
use std::{ffi::c_void, fs::File, os::windows::io::FromRawHandle, sync::atomic::{AtomicI32, AtomicU8, AtomicU32, Ordering}};
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation,
        },
        Security::SECURITY_ATTRIBUTES,
        System::{
            JobObjects::{IsProcessInJob, QueryInformationJobObject, JobObjectExtendedLimitInformation, JOBOBJECT_EXTENDED_LIMIT_INFORMATION},
            Pipes::CreatePipe,
            Threading::{
                CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW, CreateProcessW,
                DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, INFINITE,
                InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, STARTF_FORCEOFFFEEDBACK,
                STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW_FLAGS, UpdateProcThreadAttribute, WaitForSingleObject, GetCurrentProcess,
            },
        },
    },
    core::{HSTRING, PCWSTR, PWSTR},
};

/// Standard handles come from the pipes, and the launch shows no pointer feedback: measurement showed that a
/// GUI child started without `STARTF_FORCEOFFFEEDBACK` shows the "working in background" pointer for about five
/// seconds, although this helper never opens a window.
const START_FLAGS: STARTUPINFOW_FLAGS = STARTUPINFOW_FLAGS(STARTF_USESTDHANDLES.0 | STARTF_FORCEOFFFEEDBACK.0);

// Only closed launch metadata. These diagnostics cannot contain host text,
// executable paths, environment values, or another process's job data.
static PHASE: AtomicU8 = AtomicU8::new(0);
static IN_JOB: AtomicU8 = AtomicU8::new(0);
static JOB_FLAGS: AtomicU32 = AtomicU32::new(0);
static JOB_HRESULT: AtomicI32 = AtomicI32::new(0);
pub(super) fn diagnostics() -> (&'static str, u8, u32, i32) {
    let phase = ["none", "executable", "request_pipe", "reply_pipe", "private_handles", "attributes", "handle_list", "create_process", "started"]
        .get(PHASE.load(Ordering::Relaxed) as usize).copied().unwrap_or("invalid");
    (phase, IN_JOB.load(Ordering::Relaxed), JOB_FLAGS.load(Ordering::Relaxed), JOB_HRESULT.load(Ordering::Relaxed))
}

fn observe_own_job() {
    IN_JOB.store(0, Ordering::Relaxed);
    JOB_FLAGS.store(0, Ordering::Relaxed);
    JOB_HRESULT.store(0, Ordering::Relaxed);
    let mut in_job = windows::core::BOOL::default();
    let checked = unsafe { IsProcessInJob(GetCurrentProcess(), None, &mut in_job) };
    if let Err(error) = checked { JOB_HRESULT.store(error.code().0, Ordering::Relaxed); return; }
    IN_JOB.store(if in_job.as_bool() { 2 } else { 1 }, Ordering::Relaxed);
    if !in_job.as_bool() { return; }
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    match unsafe { QueryInformationJobObject(None, JobObjectExtendedLimitInformation,
        &mut limits as *mut _ as *mut c_void, size_of_val(&limits) as u32, None) } {
        Ok(()) => JOB_FLAGS.store(limits.BasicLimitInformation.LimitFlags.0, Ordering::Relaxed),
        Err(error) => JOB_HRESULT.store(error.code().0, Ordering::Relaxed),
    }
}

pub(super) struct Handle(pub HANDLE);
unsafe impl Send for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}
impl Handle {
    fn file(self) -> File {
        let handle = self.0;
        std::mem::forget(self);
        unsafe { File::from_raw_handle(handle.0) }
    }
    pub fn wait(&self) {
        unsafe {
            WaitForSingleObject(self.0, INFINITE);
        }
    }
}
fn pipe() -> windows::core::Result<(Handle, Handle)> {
    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: true.into(),
    };
    let (mut r, mut w) = (HANDLE::default(), HANDLE::default());
    unsafe { CreatePipe(&mut r, &mut w, Some(&sa), 1 << 16) }?;
    Ok((Handle(r), Handle(w)))
}
struct Attributes(LPPROC_THREAD_ATTRIBUTE_LIST);
impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe {
            DeleteProcThreadAttributeList(self.0);
        }
    }
}

pub(super) fn spawn(flag: &str) -> std::io::Result<(Handle, File, File)> {
    // The project already coordinates engine/probe process creation with this
    // lock. Close inheritable child ends before releasing it.
    let _spawn = writepilot_engine::process::spawn_lock();
    PHASE.store(1, Ordering::Relaxed);
    observe_own_job();
    let exe = std::env::current_exe()?;
    PHASE.store(2, Ordering::Relaxed);
    let (child_in, input) = pipe()?;
    PHASE.store(3, Ordering::Relaxed);
    let (output, child_out) = pipe()?;
    unsafe {
        PHASE.store(4, Ordering::Relaxed);
        SetHandleInformation(input.0, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))?;
        SetHandleInformation(output.0, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))?;
        let inherit = [child_in.0, child_out.0];
        let mut size = 0;
        PHASE.store(5, Ordering::Relaxed);
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
        // usize storage preserves the native attribute list's alignment.
        let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr() as *mut c_void);
        InitializeProcThreadAttributeList(Some(list), 1, None, &mut size)?;
        let attributes = Attributes(list);
        PHASE.store(6, Ordering::Relaxed);
        UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            Some(inherit.as_ptr() as *const c_void),
            size_of_val(&inherit),
            None,
            None,
        )?;
        let mut si = STARTUPINFOEXW::default();
        si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.dwFlags = START_FLAGS;
        si.StartupInfo.hStdInput = child_in.0;
        si.StartupInfo.hStdOutput = child_out.0;
        si.lpAttributeList = list;
        let mut command = String::new();
        writepilot_engine::process::quote_arg(&exe.to_string_lossy(), &mut command);
        command.push(' ');
        command.push_str(flag);
        let mut command: Vec<u16> = command.encode_utf16().chain([0]).collect();
        let mut info = PROCESS_INFORMATION::default();
        PHASE.store(7, Ordering::Relaxed);
        CreateProcessW(
            &HSTRING::from(exe.as_os_str()),
            Some(PWSTR(command.as_mut_ptr())),
            None,
            None,
            true,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB,
            None,
            PCWSTR::null(),
            &si.StartupInfo,
            &mut info,
        )?;
        PHASE.store(8, Ordering::Relaxed);
        let process = Handle(info.hProcess);
        let thread = Handle(info.hThread);
        drop((thread, attributes, child_in, child_out));
        Ok((process, input.file(), output.file()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_start_uses_pipes_and_suppresses_pointer_feedback() {
        assert_eq!(START_FLAGS.0, 0x100 | 0x80);
        assert!(START_FLAGS.contains(STARTF_USESTDHANDLES));
        assert!(START_FLAGS.contains(STARTF_FORCEOFFFEEDBACK));
    }
}
