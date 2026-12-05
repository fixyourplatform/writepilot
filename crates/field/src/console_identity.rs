//! An OS console association is checked in a disposable child process, never by attaching
//! the application's process. A resident child amortizes startup; every request is fresh.
use std::io::{BufRead, Read};

const MAX_FRAME: u64 = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Request {
    sequence: u64,
    pid: u32,
    hwnd: usize,
    created: u64,
}
impl Request {
    fn parse(line: &str) -> Option<Self> {
        let mut words = line.split_ascii_whitespace();
        let value = Self {
            sequence: words.next()?.parse().ok()?,
            pid: words.next()?.parse().ok()?,
            hwnd: words.next()?.parse().ok()?,
            created: words.next()?.parse().ok()?,
        };
        (words.next().is_none()
            && value.sequence != 0
            && value.pid != 0
            && value.pid != u32::MAX
            && value.hwnd != 0
            && value.created != 0)
            .then_some(value)
    }
}

fn read_frame(reader: &mut impl BufRead) -> std::io::Result<Option<String>> {
    let mut line = String::new();
    let size = reader.take(MAX_FRAME).read_line(&mut line)?;
    if size == 0 {
        return Ok(None);
    }
    if !line.ends_with('\n') || size as u64 >= MAX_FRAME {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(Some(line))
}

/// The helper's NUL-terminated wide command line: its own executable path (UTF-16, as Windows stores it) in quotes
/// exactly as written, then the mode argument. The C runtime, `CommandLineToArgvW` and Rust take a quoted program name
/// literally up to the next `"`, so backslashes stay as they are; a Windows path cannot contain `"` itself.
fn command_line(exe: &[u16], arg: &str) -> Option<Vec<u16>> {
    const QUOTE: u16 = b'"' as u16;
    if exe.is_empty() || exe.contains(&QUOTE) || exe.contains(&0) {
        return None;
    }
    let mut line = Vec::with_capacity(exe.len() + arg.len() + 4);
    line.push(QUOTE);
    line.extend_from_slice(exe);
    line.push(QUOTE);
    line.push(u16::from(b' '));
    line.extend(arg.encode_utf16());
    line.push(0);
    Some(line)
}

fn response_matches(line: &str, sequence: u64) -> bool {
    let mut words = line.split_ascii_whitespace();
    words.next().and_then(|s| s.parse::<u64>().ok()) == Some(sequence)
        && words.next() == Some("1")
        && words.next().is_none()
}

#[cfg(windows)]
pub(super) use win::Client;
#[cfg(windows)]
pub use win::helper_from_args;

#[cfg(windows)]
mod win {
    use super::*;
    use std::{
        ffi::c_void,
        fs::File,
        io::{BufReader, Write},
        os::windows::{
            ffi::OsStrExt,
            io::{AsRawHandle, FromRawHandle},
        },
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        thread::{self, JoinHandle},
        time::{Duration, Instant},
    };
    use windows::{
        Win32::{
            Foundation::{
                CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, ERROR_NOT_FOUND, FILETIME,
                HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, HWND, SetHandleInformation,
                WAIT_TIMEOUT,
            },
            Security::SECURITY_ATTRIBUTES,
            Storage::FileSystem::{
                CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_READ,
                FILE_SHARE_WRITE, OPEN_EXISTING,
            },
            System::{
                Console::{
                    AttachConsole, FreeConsole, GetConsoleWindow, GetStdHandle, STD_INPUT_HANDLE,
                    STD_OUTPUT_HANDLE,
                },
                IO::CancelSynchronousIo,
                JobObjects::{
                    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
                    SetInformationJobObject,
                },
                Pipes::CreatePipe,
                Threading::{
                    CreateProcessW, DETACHED_PROCESS, DeleteProcThreadAttributeList,
                    EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetProcessTimes, INFINITE,
                    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcess,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION,
                    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
                    STARTF_FORCEOFFFEEDBACK, STARTF_USESTDHANDLES, STARTUPINFOEXW,
                    STARTUPINFOW_FLAGS, TerminateProcess, UpdateProcThreadAttribute,
                    WaitForSingleObject,
                },
            },
            UI::WindowsAndMessaging::{
                GA_ROOT, GUITHREADINFO, GetAncestor, GetForegroundWindow, GetGUIThreadInfo,
                GetWindowThreadProcessId, IsWindowVisible,
            },
        },
        core::{HSTRING, PCWSTR, PWSTR, w},
    };

    const ARG: &str = "--writepilot-console-identity";
    const DEADLINE: Duration = Duration::from_millis(500);
    static ENTRYPOINT_REGISTERED: AtomicBool = AtomicBool::new(false);
    /// Standard handles come from the pipes, and the launch shows no pointer feedback: measurement showed that a
    /// GUI child started without `STARTF_FORCEOFFFEEDBACK` shows the "working in background" pointer for about five
    /// seconds on every console focus, although this helper never opens a window.
    const START_FLAGS: STARTUPINFOW_FLAGS =
        STARTUPINFOW_FLAGS(STARTF_USESTDHANDLES.0 | STARTF_FORCEOFFFEEDBACK.0);
    #[derive(Default)]
    pub(crate) struct Client {
        helper: Option<Helper>,
    }

    struct Handle(HANDLE);
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    impl Handle {
        fn file(self) -> File {
            let handle = self.0;
            std::mem::forget(self);
            // SAFETY: the handle is owned and open, and ownership moves into the File without a second close.
            unsafe { File::from_raw_handle(handle.0) }
        }
    }
    /// An anonymous pipe as (read end, write end), both inheritable until the caller clears the parent's end.
    fn pipe() -> Option<(Handle, Handle)> {
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: true.into(),
        };
        let (mut read, mut write) = (HANDLE::default(), HANDLE::default());
        // SAFETY: both out-pointers are locals and the attributes outlive the call.
        unsafe { CreatePipe(&mut read, &mut write, Some(&attributes), 0).ok()? };
        Some((Handle(read), Handle(write)))
    }
    /// An inheritable write handle to the `NUL` device: the helper's standard error, which nothing reads.
    fn null_device() -> Option<Handle> {
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: true.into(),
        };
        // SAFETY: the name is a static wide string and the attributes outlive the call.
        unsafe {
            CreateFileW(
                w!("NUL"),
                FILE_GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                Some(&attributes),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .ok()
        }
        .map(Handle)
    }
    struct Attributes(LPPROC_THREAD_ATTRIBUTE_LIST);
    impl Drop for Attributes {
        fn drop(&mut self) {
            // SAFETY: the list was initialised by InitializeProcThreadAttributeList and its buffer outlives this guard.
            unsafe { DeleteProcThreadAttributeList(self.0) };
        }
    }
    /// Starts this executable in helper mode with only its two pipe ends and `NUL` inherited. Returns the process and
    /// the parent's ends (request writer, reply reader).
    fn spawn_helper() -> Option<(Handle, File, File)> {
        let exe = std::env::current_exe().ok()?;
        let wide_exe: Vec<u16> = exe.as_os_str().encode_wide().collect();
        let mut command = command_line(&wide_exe, ARG)?;
        let (child_in, input) = pipe()?;
        let (output, child_out) = pipe()?;
        let child_err = null_device()?;
        // SAFETY: the handles are open and owned by the guards above.
        unsafe {
            SetHandleInformation(input.0, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)).ok()?;
            SetHandleInformation(output.0, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)).ok()?;
        }
        let inherit = [child_in.0, child_out.0, child_err.0];
        let mut size = 0;
        // SAFETY: the first call only reports the size; it fails by design with an insufficient buffer.
        let _ = unsafe { InitializeProcThreadAttributeList(None, 1, None, &mut size) };
        // usize storage preserves the native attribute list's alignment.
        let mut storage = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr() as *mut c_void);
        // SAFETY: the buffer has the size reported above and outlives the guard, which is declared after it.
        unsafe { InitializeProcThreadAttributeList(Some(list), 1, None, &mut size).ok()? };
        let attributes = Attributes(list);
        // SAFETY: the handle array outlives CreateProcessW below; the list is initialised for one attribute.
        unsafe {
            UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(inherit.as_ptr() as *const c_void),
                std::mem::size_of_val(&inherit),
                None,
                None,
            )
            .ok()?
        };
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = START_FLAGS;
        startup.StartupInfo.hStdInput = child_in.0;
        startup.StartupInfo.hStdOutput = child_out.0;
        startup.StartupInfo.hStdError = child_err.0;
        startup.lpAttributeList = list;
        let mut info = PROCESS_INFORMATION::default();
        // SAFETY: the command line is a writable NUL-terminated buffer, the startup structure, its attribute list and
        // the inherited handles are alive for the call, and the out-structure is a local.
        unsafe {
            CreateProcessW(
                &HSTRING::from(exe.as_os_str()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                true,
                // The helper attaches to another process's console, so it must not get one of its own.
                DETACHED_PROCESS | EXTENDED_STARTUPINFO_PRESENT,
                None,
                PCWSTR::null(),
                &startup.StartupInfo,
                &mut info,
            )
            .ok()?
        };
        let process = Handle(info.hProcess);
        // The child's ends stay open only in the child, so the reply reader sees the end of data when it exits.
        drop((
            Handle(info.hThread),
            attributes,
            child_in,
            child_out,
            child_err,
        ));
        Some((process, input.file(), output.file()))
    }
    fn created(process: HANDLE) -> Option<u64> {
        let (mut creation, mut exit, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        unsafe { GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user).ok()? };
        Some((u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime))
    }
    fn process(pid: u32) -> Option<Handle> {
        unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                pid,
            )
            .ok()
        }
        .map(Handle)
    }
    fn alive(process: HANDLE) -> bool {
        (unsafe { WaitForSingleObject(process, 0) }) == WAIT_TIMEOUT
    }

    pub(crate) struct Proof {
        process: Handle,
        pid: u32,
        hwnd: HWND,
        created: u64,
    }
    impl Proof {
        fn open(hwnd: HWND, pid: u32) -> Option<Self> {
            let process = process(pid)?;
            let created = created(process.0)?;
            let proof = Self {
                process,
                pid,
                hwnd,
                created,
            };
            proof.current().then_some(proof)
        }
        pub(crate) fn current(&self) -> bool {
            if !alive(self.process.0) || created(self.process.0) != Some(self.created) {
                return false;
            }
            unsafe {
                if GetForegroundWindow() != self.hwnd
                    || !IsWindowVisible(self.hwnd).as_bool()
                    || GetAncestor(self.hwnd, GA_ROOT) != self.hwnd
                {
                    return false;
                }
                let mut pid = 0;
                let tid = GetWindowThreadProcessId(self.hwnd, Some(&mut pid));
                let mut gui = GUITHREADINFO {
                    cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                    ..Default::default()
                };
                tid != 0
                    && pid == self.pid
                    // ConsoleSetWindowOwner exposes the client TID; zero asks Windows for
                    // the actual foreground GUI thread instead of that console client.
                    && GetGUIThreadInfo(0, &mut gui).is_ok()
                    && gui.hwndFocus == self.hwnd
            }
        }
    }

    impl Client {
        /// Stack-owned by the reader worker; no joining cleanup can run from a TLS destructor.
        pub(crate) fn shutdown(&mut self) {
            self.helper.take();
        }

        /// No positive identity cache: keeping the child alive does not reuse any prior proof.
        pub(crate) fn prove(&mut self, hwnd: HWND, pid: u32) -> (Option<Proof>, u64, u64) {
            if !ENTRYPOINT_REGISTERED.load(Ordering::Acquire) {
                return (None, 0, 0);
            }
            let Some(proof) = Proof::open(hwnd, pid) else {
                return (None, 0, 0);
            };
            let launch = Instant::now();
            let launch_us = if self.helper.is_none() {
                self.helper = Helper::start();
                launch.elapsed().as_micros() as u64
            } else {
                0
            };
            let request_start = Instant::now();
            let accepted = self
                .helper
                .as_mut()
                .is_some_and(|helper| helper.check(&proof));
            let round_trip_us = request_start.elapsed().as_micros() as u64;
            if !accepted {
                self.shutdown();
            }
            (
                (accepted && proof.current()).then_some(proof),
                launch_us,
                round_trip_us,
            )
        }
    }

    struct Helper {
        process: Handle,
        input: Option<File>,
        responses: Option<mpsc::Receiver<String>>,
        reader: Option<JoinHandle<()>>,
        job: Option<Handle>,
        sequence: u64,
    }
    impl Helper {
        fn start() -> Option<Self> {
            let job = Handle(unsafe { CreateJobObjectW(None, PCWSTR::null()).ok()? });
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    &limits as *const _ as *const _,
                    std::mem::size_of_val(&limits) as u32,
                )
                .ok()?
            };
            let (process, input, output) = spawn_helper()?;
            let mut helper = Self {
                process,
                input: Some(input),
                responses: None,
                reader: None,
                job: Some(job),
                sequence: 0,
            };
            // The child waits for its first numeric request. It cannot attach before assignment.
            // SAFETY: both handles are owned by this helper and open; on failure drop terminates and waits the child.
            unsafe { AssignProcessToJobObject(helper.job.as_ref()?.0, helper.process.0).ok()? };
            let (reader, responses) = start_reader(output)?;
            helper.reader = Some(reader);
            helper.responses = Some(responses);
            Some(helper)
        }
        fn check(&mut self, proof: &Proof) -> bool {
            let Some(sequence) = self.sequence.checked_add(1) else {
                return false;
            };
            self.sequence = sequence;
            let Some(input) = self.input.as_mut() else {
                return false;
            };
            if writeln!(
                input,
                "{sequence} {} {} {}",
                proof.pid, proof.hwnd.0 as usize, proof.created
            )
            .is_err()
                || input.flush().is_err()
            {
                return false;
            }
            self.responses.as_ref().is_some_and(|rx| {
                rx.recv_timeout(DEADLINE)
                    .is_ok_and(|line| response_matches(&line, sequence))
            })
        }
    }
    impl Drop for Helper {
        fn drop(&mut self) {
            self.input.take();
            self.responses.take();
            // Closing this non-inherited job also terminates this child if its API call stalls.
            self.job.take();
            // SAFETY: the process handle is owned by this helper and open until the end of drop.
            unsafe {
                // The process may already have exited; the wait below covers both cases.
                let _ = TerminateProcess(self.process.0, 1);
                WaitForSingleObject(self.process.0, INFINITE);
            }
            if let Some(reader) = self.reader.take() {
                stop_reader(reader);
            }
        }
    }

    /// The reply reader: forwards each bounded frame from the helper until the end of data, a read error or a closed
    /// receiver.
    fn start_reader(output: File) -> Option<(JoinHandle<()>, mpsc::Receiver<String>)> {
        let (tx, rx) = mpsc::sync_channel(1);
        let reader = thread::Builder::new()
            .name("console-proof-reply".into())
            .spawn(move || {
                let mut output = BufReader::new(output);
                while let Ok(Some(line)) = read_frame(&mut output) {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some((reader, rx))
    }
    /// Ends the reply reader even when some other process still holds the pipe's write end.
    fn stop_reader(reader: JoinHandle<()>) {
        // A process started elsewhere at the moment of our launch may have inherited the reply pipe's write end, so
        // the helper's death need not end the reader's data; cancelling its blocking read does. A cancel can land
        // between two reads, hence the loop until the thread has actually finished.
        while !reader.is_finished() {
            // SAFETY: the JoinHandle keeps the reader thread's handle open; the cancel affects only synchronous I/O
            // issued by that thread, which reads nothing but the reply pipe.
            let cancelled = unsafe { CancelSynchronousIo(HANDLE(reader.as_raw_handle())) };
            // ERROR_NOT_FOUND: the thread is between reads. Any other failure would repeat forever, so the join below
            // waits as before.
            if cancelled.is_err_and(|e| e.code() != ERROR_NOT_FOUND.to_hresult()) {
                break;
            }
            std::thread::yield_now();
        }
        let _ = reader.join();
    }

    fn duplicate_pipe(which: windows::Win32::System::Console::STD_HANDLE) -> Option<File> {
        let source = unsafe { GetStdHandle(which).ok()? };
        let mut duplicate = HANDLE::default();
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                source,
                GetCurrentProcess(),
                &mut duplicate,
                0,
                false,
                DUPLICATE_SAME_ACCESS,
            )
            .ok()?
        };
        Some(unsafe { File::from_raw_handle(duplicate.0) })
    }
    fn inspect(request: Request) -> bool {
        unsafe {
            if !GetConsoleWindow().0.is_null() {
                return false;
            }
            let Some(target) = process(request.pid) else {
                return false;
            };
            if !alive(target.0) || created(target.0) != Some(request.created) {
                return false;
            }
            if AttachConsole(request.pid).is_err() {
                return false;
            }
            let matched = GetConsoleWindow().0 as usize == request.hwnd;
            // A positive response is impossible while the helper remains attached.
            let detached = FreeConsole().is_ok() && GetConsoleWindow().0.is_null();
            matched && detached && alive(target.0) && created(target.0) == Some(request.created)
        }
    }
    /// Call before the consumer starts any UI, logging, worker or single-instance dispatch.
    /// A normal invocation registers this executable as supporting the private helper mode.
    pub fn helper_from_args() -> Option<i32> {
        let mut args = std::env::args_os().skip(1);
        if args.next().as_deref() != Some(std::ffi::OsStr::new(ARG)) {
            ENTRYPOINT_REGISTERED.store(true, Ordering::Release);
            return None;
        }
        if args.next().is_some() {
            return Some(2);
        }
        Some(run_helper().unwrap_or(2))
    }
    fn run_helper() -> Option<i32> {
        // These duplicated pipe handles survive Attach/FreeConsole's process stdio table changes.
        let mut input = BufReader::new(duplicate_pipe(STD_INPUT_HANDLE)?);
        let mut output = duplicate_pipe(STD_OUTPUT_HANDLE)?;
        let mut previous = 0_u64;
        loop {
            let Some(line) = read_frame(&mut input).ok()? else {
                return Some(0);
            };
            let request = Request::parse(&line)?;
            if Some(request.sequence) != previous.checked_add(1) {
                return Some(2);
            }
            previous = request.sequence;
            let accepted = inspect(request);
            writeln!(output, "{} {}", request.sequence, u8::from(accepted)).ok()?;
            output.flush().ok()?;
            if !accepted {
                return Some(1);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The write end stays open for the whole test, as if another process had inherited it: the reader never sees
        /// the end of data, so only the cancelled read can let `stop_reader` return.
        #[test]
        fn stop_reader_ends_a_read_blocked_by_a_write_end_held_elsewhere() {
            let (read, write) = pipe().expect("pipe");
            // SAFETY: both handles are open and owned by the guards; the test's pipe is not for any child process.
            unsafe {
                SetHandleInformation(read.0, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))
                    .expect("read end");
                SetHandleInformation(write.0, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))
                    .expect("write end");
            }
            let mut writer = write.file();
            let (reader, responses) = start_reader(read.file()).expect("reader thread");
            // A received frame proves the reader has looped back into its next blocking read.
            writer.write_all(b"1 1\n").expect("write frame");
            let frame = responses.recv_timeout(Duration::from_secs(5));
            assert_eq!(frame.as_deref(), Ok("1 1\n"));
            drop(responses);
            let (done_tx, done_rx) = mpsc::channel();
            let stopper = thread::spawn(move || {
                stop_reader(reader);
                let _ = done_tx.send(());
            });
            // The test's own limit, not product behaviour: without the cancel loop this waits for the write end.
            let stopped = done_rx.recv_timeout(Duration::from_secs(10));
            drop(writer);
            let _ = stopper.join();
            assert!(
                stopped.is_ok(),
                "stop_reader stayed blocked while the write end was open"
            );
        }

        #[test]
        fn helper_start_uses_pipes_and_suppresses_pointer_feedback() {
            assert_eq!(START_FLAGS.0, 0x100 | 0x80);
            assert!(START_FLAGS.contains(STARTF_USESTDHANDLES));
            assert!(START_FLAGS.contains(STARTF_FORCEOFFFEEDBACK));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protocol_rejects_special_pid_missing_identity_and_extra_fields() {
        assert_eq!(
            Request::parse("1 123 456 789\n"),
            Some(Request {
                sequence: 1,
                pid: 123,
                hwnd: 456,
                created: 789
            })
        );
        for input in [
            "0 123 456 789",
            "1 0 456 789",
            "1 4294967295 456 789",
            "1 123 0 789",
            "1 123 456 0",
            "1 123 456",
            "1 123 456 789 extra",
            "1 -1 456 789",
        ] {
            assert_eq!(Request::parse(input), None, "{input}");
        }
    }
    #[test]
    fn helper_command_line_quotes_the_executable_as_written() {
        let line = |exe: &str| {
            let wide: Vec<u16> = exe.encode_utf16().collect();
            command_line(&wide, "--mode").map(|l| String::from_utf16(&l).unwrap())
        };
        assert_eq!(
            line(r"C:\Program Files\Пишущий пилот\writepilot.exe").as_deref(),
            Some("\"C:\\Program Files\\Пишущий пилот\\writepilot.exe\" --mode\0")
        );
        assert_eq!(line(r"C:\odd\").as_deref(), Some("\"C:\\odd\\\" --mode\0"));
        for bad in ["", r#"C:\a"b.exe"#, "C:\\a\0b.exe"] {
            assert_eq!(line(bad), None, "{bad:?}");
        }
    }
    #[test]
    fn response_requires_current_generation_and_explicit_success() {
        assert!(response_matches("9 1\n", 9));
        for line in ["8 1", "10 1", "9 0", "9 true", "9 1 1", "", "1"] {
            assert!(!response_matches(line, 9), "{line}");
        }
    }
    #[test]
    fn bounded_frames_reject_truncation_and_overlong_input() {
        assert_eq!(
            read_frame(&mut std::io::Cursor::new("1 1\n")).unwrap(),
            Some("1 1\n".into())
        );
        assert_eq!(read_frame(&mut std::io::Cursor::new("")).unwrap(), None);
        assert!(read_frame(&mut std::io::Cursor::new("1 1")).is_err());
        assert!(read_frame(&mut std::io::Cursor::new(format!("{}\n", "1".repeat(128)))).is_err());
    }
}
