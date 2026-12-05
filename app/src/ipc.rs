//! Named-pipe server between `writepilot.exe` and the window process `ui\WritePilot.UI.exe` (the
//! protocol is `contract/README.md`).
//!
//! - [`pipe_name`] — `\\.\pipe\WritePilot.UI.<SessionId>`.
//! - [`Server::start`] creates the single pipe instance with `FILE_FLAG_FIRST_PIPE_INSTANCE` and a DACL of the current
//!   user's SID only; a taken name returns the OS error and the caller writes `{"event":"ui_pipe_busy"}`. The instance
//!   is reused for every connection, so the name is never free for another process while the server lives.
//! - Every client is checked before a byte is read: its PID (`GetNamedPipeClientProcessId`) and image path
//!   (`QueryFullProcessImageNameW`) must equal the [`Expected`] window process set by [`Server::expect`]; otherwise the
//!   pipe is disconnected and `{"event":"ui_client_rejected"}` is logged.
//! - Handshake: the first frame must be `hello` with `contract` = [`CONTRACT`]; the answer is `welcome`, else `refused`
//!   with a reason and a disconnect.
//! - Each `call` runs on its own thread, so a slow command does not hold the others; frames are written under one lock.
//!   The `rewrite_*` commands are the exception ([`in_order`]): they run one after another in the order they came, on one
//!   thread per connection, as the former window's commands did on the main thread (two `rewrite_resize` of one view
//!   must not land in reverse).
//!   A reply that outlives its connection is dropped, never sent to the next client.
//! - A frame that cannot be written within [`WRITE_TIMEOUT`] (a client that stopped reading) breaks the connection with
//!   `{"event":"ui_write_timeout"}`: `emit`, `show` and `quit` are called from the main thread too (tray menu,
//!   `WM_COPYDATA`), which must not wait longer for a hung window process.
//! - [`Server::emit`] and [`Server::quit`] do nothing without a connected client; [`Server::show`] waits for the next
//!   `welcome`, the last request per window (two opens of one window show it once; `main` does not drop `rewrite`).
//! - When a connection that passed the handshake ends, the hook set with [`Server::on_gone`] runs: the
//!   Rewrite open in the main process must not outlive its window.
//! - The log gets message types, command names and reasons only, never arguments, replies or event payloads: they can
//!   hold the user's text.
//!
//! The server lives as long as the process: there is no stop.
use std::io;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{json, Value};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{
    ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject,
};

/// Version of the contract in `hello` and `welcome`; both sides must carry the same number.
pub const CONTRACT: u64 = 1;
/// A line longer than this is not a frame of ours: the connection is dropped instead of growing the buffer.
const MAX_FRAME: usize = 8 << 20;
const BUFFER: u32 = 64 * 1024;
/// The longest one frame may take to write before the connection is broken.
const WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Runs one command: `(cmd, args)` → the value of `ok`, or the text of `err`.
pub type Handler = Arc<dyn Fn(&str, Value) -> Result<Value, String> + Send + Sync>;
/// Receives one journal record (the caller adds the time and writes `app.log`).
pub type Log = Arc<dyn Fn(Value) + Send + Sync>;

/// The window process the server accepts: the one the main process started itself.
#[derive(Clone, Debug)]
pub struct Expected {
    pub pid: u32,
    pub image: PathBuf,
}

/// `\\.\pipe\WritePilot.UI.<SessionId>` of the current process.
pub fn pipe_name() -> String {
    let mut session = 0u32;
    // shortcut: session 0 if the call fails (it does not for the current process); the name then stays unique per user by the DACL.
    let _ = unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) };
    format!(r"\\.\pipe\WritePilot.UI.{session}")
}

#[derive(Clone)]
pub struct Server(Arc<Inner>);

struct Inner {
    pipe: Owned,
    expected: Mutex<Option<Expected>>,
    out: Mutex<Out>,
    handler: Handler,
    log: Log,
    on_gone: Mutex<Option<Gone>>,
}

/// Runs when the window process is gone ([`Server::on_gone`]).
pub type Gone = Arc<dyn Fn() + Send + Sync>;

/// The write side, one lock for every frame.
struct Out {
    /// Bumped when a connection ends: a call thread replies only while its generation is current.
    generation: u64,
    /// `welcome` was sent and the client is still there.
    open: bool,
    /// The last `show` per window asked for while no client was connected, in the order asked.
    pending_show: Vec<Value>,
    event: Owned,
}

impl Server {
    /// Creates the pipe `name` and starts accepting clients on a thread. `expected` may be `None` until the window
    /// process is started ([`Server::expect`]); every client is refused while it is `None`.
    pub fn start(name: &str, expected: Option<Expected>, handler: Handler, log: Log) -> io::Result<Server> {
        let sd = user_only_descriptor()?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0 .0,
            bInheritHandle: false.into(),
        };
        let pipe = unsafe {
            CreateNamedPipeW(
                &HSTRING::from(name),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                BUFFER,
                BUFFER,
                0,
                Some(&attributes),
            )
        };
        if pipe == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let inner = Arc::new(Inner {
            pipe: Owned(pipe),
            expected: Mutex::new(expected),
            out: Mutex::new(Out { generation: 0, open: false, pending_show: Vec::new(), event: new_event()? }),
            handler,
            log,
            on_gone: Mutex::new(None),
        });
        let read_event = new_event()?;
        let serving = inner.clone();
        std::thread::Builder::new().name("ui-pipe".into()).spawn(move || serve(&serving, &read_event))?;
        Ok(Server(inner))
    }

    /// Starts the window process with `launch` and makes it the expected client. The lock is held during `launch`, so
    /// a client connecting right after the start is checked against the new PID, not the previous one.
    pub fn expect<T>(&self, launch: impl FnOnce() -> io::Result<(Expected, T)>) -> io::Result<T> {
        let mut expected = lock(&self.0.expected);
        let (next, value) = launch()?;
        *expected = Some(next);
        Ok(value)
    }

    /// A client passed the check and the handshake and is still connected.
    #[cfg(test)]
    pub fn connected(&self) -> bool {
        lock(&self.0.out).open
    }

    /// Sends the event `name` to the connected client; nothing without one.
    pub fn emit(&self, name: &str, payload: Value) {
        let mut out = lock(&self.0.out);
        if out.open {
            let _ = self.0.write(&mut out, &json!({"type": "event", "name": name, "payload": payload}));
        }
    }

    /// Asks the window process to show `window` (`main` or `rewrite`) at `step`; before a connection the request waits
    /// for the next `welcome`.
    pub fn show(&self, window: &str, step: Option<&str>) {
        let frame = json!({"type": "show", "window": window, "step": step});
        let mut out = lock(&self.0.out);
        if out.open {
            let _ = self.0.write(&mut out, &frame);
        } else {
            out.pending_show.retain(|f| f["window"] != window);
            out.pending_show.push(frame);
        }
    }

    /// Sets the hook run when a connected window process is gone (the pipe broke or the process exited, [`Server::gone`]).
    pub fn on_gone(&self, hook: Gone) {
        *lock(&self.0.on_gone) = Some(hook);
    }

    /// Runs the [`Server::on_gone`] hook; the hook must bear a second call for the same loss (the pipe and the exit).
    pub fn gone(&self) {
        self.0.gone();
    }

    /// Asks the connected window process to exit; nothing without one. `true` when the request was written.
    pub fn quit(&self) -> bool {
        let mut out = lock(&self.0.out);
        out.open && self.0.write(&mut out, &json!({"type": "quit"})).is_ok()
    }

    #[cfg(test)]
    pub fn expected_pid(&self) -> Option<u32> {
        lock(&self.0.expected).as_ref().map(|e| e.pid)
    }
}

impl Inner {
    fn write(&self, out: &mut Out, frame: &Value) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(frame).map_err(io::Error::other)?;
        bytes.push(b'\n');
        let deadline = std::time::Instant::now() + WRITE_TIMEOUT;
        let mut done = 0;
        while done < bytes.len() {
            let rest = &bytes[done..];
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match overlapped(self.pipe.0, out.event.0, Some(left), |ov| unsafe { WriteFile(self.pipe.0, Some(rest), None, Some(ov)) }) {
                Ok(n) => done += n as usize,
                Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                    // the client stopped reading: drop it; its read fails and the serve thread ends the session
                    if std::mem::replace(&mut out.open, false) {
                        self.log(json!({"event": "ui_write_timeout"}));
                    }
                    let _ = unsafe { DisconnectNamedPipe(self.pipe.0) };
                    return Err(e);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn reply(&self, generation: u64, frame: &Value) {
        let mut out = lock(&self.out);
        if out.open && out.generation == generation {
            let _ = self.write(&mut out, frame);
        }
    }

    fn log(&self, line: Value) {
        (self.log)(line);
    }

    fn gone(&self) {
        let hook = lock(&self.on_gone).clone();
        if let Some(hook) = hook {
            hook();
        }
    }
}

fn serve(inner: &Arc<Inner>, read_event: &Owned) {
    loop {
        let mut greeted = false;
        if let Err(e) = connect(inner.pipe.0, read_event.0) {
            inner.log(json!({"event": "ui_pipe_error", "error": e.to_string()}));
            std::thread::sleep(std::time::Duration::from_secs(1));
        } else {
            greeted = session(inner, read_event);
        }
        {
            let mut out = lock(&inner.out);
            out.open = false;
            out.generation += 1;
        }
        let _ = unsafe { DisconnectNamedPipe(inner.pipe.0) };
        if greeted {
            inner.gone();
        }
    }
}

fn connect(pipe: HANDLE, event: HANDLE) -> io::Result<()> {
    let mut ov = OVERLAPPED { hEvent: event, ..Default::default() };
    match unsafe { ConnectNamedPipe(pipe, Some(&mut ov)) } {
        Ok(()) => {}
        // The client opened the pipe before this call: connected, and the event is not signalled.
        Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => return Ok(()),
        Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {}
        Err(e) => return Err(e.into()),
    }
    let mut n = 0;
    unsafe { GetOverlappedResult(pipe, &ov, &mut n, true) }?;
    Ok(())
}

/// One connection; `true` when it got past the handshake (its end is then the window process gone).
fn session(inner: &Arc<Inner>, read_event: &Owned) -> bool {
    let mut pid = 0u32;
    if let Err(e) = unsafe { GetNamedPipeClientProcessId(inner.pipe.0, &mut pid) } {
        inner.log(json!({"event": "ui_client_rejected", "reason": format!("no client pid: {e}")}));
        return false;
    }
    if let Err(reason) = check_client(lock(&inner.expected).as_ref(), pid, image_of(pid).as_deref()) {
        inner.log(json!({"event": "ui_client_rejected", "pid": pid, "reason": reason}));
        return false;
    }
    let mut lines = Lines { pipe: inner.pipe.0, event: read_event.0, buf: Vec::new() };
    let Some(first) = lines.next_frame(inner) else {
        inner.log(json!({"event": "ui_disconnected", "before": "hello"}));
        return false;
    };
    let generation = {
        let mut out = lock(&inner.out);
        if let Err(reason) = hello_verdict(&first) {
            let _ = inner.write(&mut out, &json!({"type": "refused", "reason": reason}));
            drop(out);
            inner.log(json!({"event": "ui_refused", "reason": reason}));
            return false;
        }
        if inner.write(&mut out, &json!({"type": "welcome", "contract": CONTRACT, "host_pid": std::process::id()})).is_err() {
            return false;
        }
        out.open = true;
        for show in std::mem::take(&mut out.pending_show) {
            let _ = inner.write(&mut out, &show);
        }
        out.generation
    };
    inner.log(json!({"event": "ui_connected", "pid": pid}));
    // the ordered commands of this connection; the thread ends when the sender goes with the connection
    let mut ordered: Option<std::sync::mpsc::Sender<(u64, String, Value)>> = None;
    while let Some(frame) = lines.next_frame(inner) {
        let Some((id, cmd, args)) = parse_call(&frame) else {
            inner.log(json!({"event": "ui_pipe_bad_frame", "type": frame.get("type").and_then(Value::as_str)}));
            continue;
        };
        if in_order(&cmd) {
            if ordered.is_none() {
                let (tx, rx) = std::sync::mpsc::channel::<(u64, String, Value)>();
                let worker = inner.clone();
                if std::thread::Builder::new()
                    .name("ui-call-ordered".into())
                    .spawn(move || rx.into_iter().for_each(|(id, cmd, args)| run_call(&worker, generation, id, &cmd, args)))
                    .is_ok()
                {
                    ordered = Some(tx);
                }
            }
            let sent = match &ordered {
                Some(tx) => tx.send((id, cmd, args)).is_ok(),
                None => false,
            };
            if !sent {
                inner.reply(generation, &reply_frame(id, Err("no thread for the call".into())));
            }
            continue;
        }
        let worker = inner.clone();
        let spawned = std::thread::Builder::new().name("ui-call".into()).spawn(move || run_call(&worker, generation, id, &cmd, args));
        if spawned.is_err() {
            inner.reply(generation, &reply_frame(id, Err("no thread for the call".into())));
        }
    }
    inner.log(json!({"event": "ui_disconnected"}));
    true
}

/// The commands that run one after another in the order they came: those of the Rewrite window.
fn in_order(cmd: &str) -> bool {
    cmd.starts_with("rewrite_")
}

fn run_call(inner: &Inner, generation: u64, id: u64, cmd: &str, args: Value) {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| (inner.handler)(cmd, args))).unwrap_or_else(|_| Err(format!("{cmd} panicked")));
    if result.is_err() {
        inner.log(json!({"event": "ui_call_failed", "cmd": cmd}));
    }
    inner.reply(generation, &reply_frame(id, result));
}

/// `Ok` when the client is the expected window process; otherwise the reason for the journal.
fn check_client(expected: Option<&Expected>, pid: u32, image: Option<&Path>) -> Result<(), String> {
    let Some(expected) = expected else { return Err("no window process was started".into()) };
    if pid != expected.pid {
        return Err(format!("pid {pid} is not the started window process {}", expected.pid));
    }
    match image {
        Some(image) if same_path(image, &expected.image) => Ok(()),
        Some(image) => Err(format!("image {} is not {}", image.display(), expected.image.display())),
        None => Err("image path unreadable".into()),
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().to_lowercase();
    norm(a) == norm(b)
}

/// `Ok` for `{"type":"hello","contract":CONTRACT}`, otherwise the reason sent in `refused`.
fn hello_verdict(frame: &Value) -> Result<(), String> {
    if frame.get("type").and_then(Value::as_str) != Some("hello") {
        return Err("hello expected".into());
    }
    match frame.get("contract").and_then(Value::as_u64) {
        Some(CONTRACT) => Ok(()),
        other => Err(format!("contract {}, server {CONTRACT}", other.map_or("missing".into(), |c| c.to_string()))),
    }
}

/// `(id, cmd, args)` of a `call`; `args` defaults to `{}` as an `invoke` without arguments.
fn parse_call(frame: &Value) -> Option<(u64, String, Value)> {
    if frame.get("type").and_then(Value::as_str) != Some("call") {
        return None;
    }
    let id = frame.get("id")?.as_u64()?;
    let cmd = frame.get("cmd")?.as_str()?.to_string();
    Some((id, cmd, frame.get("args").cloned().unwrap_or_else(|| json!({}))))
}

fn reply_frame(id: u64, result: Result<Value, String>) -> Value {
    match result {
        Ok(value) => json!({"type": "reply", "id": id, "ok": value}),
        Err(text) => json!({"type": "reply", "id": id, "err": text}),
    }
}

/// Cuts the first complete line (without `\n`) off `buf`.
fn take_line(buf: &mut Vec<u8>) -> Option<Vec<u8>> {
    let end = buf.iter().position(|&b| b == b'\n')?;
    let mut line: Vec<u8> = buf.drain(..=end).collect();
    line.pop();
    Some(line)
}

struct Lines {
    pipe: HANDLE,
    event: HANDLE,
    buf: Vec<u8>,
}

impl Lines {
    /// The next JSON frame; `None` when the client is gone or sent a line longer than [`MAX_FRAME`]. A line that is not
    /// JSON is logged and skipped.
    fn next_frame(&mut self, inner: &Inner) -> Option<Value> {
        loop {
            while let Some(line) = take_line(&mut self.buf) {
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                match serde_json::from_slice(&line) {
                    Ok(frame) => return Some(frame),
                    Err(_) => inner.log(json!({"event": "ui_pipe_bad_frame", "type": "invalid_json"})),
                }
            }
            if self.buf.len() > MAX_FRAME {
                inner.log(json!({"event": "ui_pipe_bad_frame", "type": "too_long"}));
                return None;
            }
            let mut chunk = vec![0u8; BUFFER as usize];
            let n = overlapped(self.pipe, self.event, None, |ov| unsafe { ReadFile(self.pipe, Some(&mut chunk[..]), None, Some(ov)) })
                .ok()?;
            if n == 0 {
                return None;
            }
            self.buf.extend_from_slice(&chunk[..n as usize]);
        }
    }
}

/// Starts an overlapped operation and waits for it on its own event (a read and a write run at once on the handle), at
/// most `timeout`: then the operation is cancelled and the error is `TimedOut`.
fn overlapped(
    pipe: HANDLE,
    event: HANDLE,
    timeout: Option<std::time::Duration>,
    start: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>,
) -> io::Result<u32> {
    let mut ov = OVERLAPPED { hEvent: event, ..Default::default() };
    if let Err(e) = start(&mut ov) {
        if e.code() != ERROR_IO_PENDING.to_hresult() {
            return Err(e.into());
        }
    }
    let mut n = 0;
    if let Some(timeout) = timeout
        && unsafe { WaitForSingleObject(event, timeout.as_millis().min(u128::from(u32::MAX - 1)) as u32) } == WAIT_TIMEOUT
    {
        // the OVERLAPPED lives on this stack: wait until the cancelled operation has ended before leaving
        let _ = unsafe { CancelIoEx(pipe, Some(&ov)) };
        let _ = unsafe { GetOverlappedResult(pipe, &ov, &mut n, true) };
        return Err(io::ErrorKind::TimedOut.into());
    }
    unsafe { GetOverlappedResult(pipe, &ov, &mut n, true) }?;
    Ok(n)
}

fn image_of(pid: u32) -> Option<PathBuf> {
    let process = Owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?);
    let mut buf = vec![0u16; 32768];
    let mut len = buf.len() as u32;
    unsafe { QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.ok()?;
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
}

/// A security descriptor whose DACL allows the current user's SID only (`D:P(A;;GA;;;<SID>)`).
fn user_only_descriptor() -> io::Result<LocalDescriptor> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)?;
        let token = Owned(token);
        let mut len = 0u32;
        let _ = GetTokenInformation(token.0, TokenUser, None, 0, &mut len);
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        GetTokenInformation(token.0, TokenUser, Some(buf.as_mut_ptr().cast()), len, &mut len)?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut sid = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut sid)?;
        let text = sid.to_string();
        LocalFree(Some(HLOCAL(sid.0.cast())));
        let sddl = HSTRING::from(format!("D:P(A;;GA;;;{})", text.map_err(io::Error::other)?));
        let mut sd = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(&sddl, SDDL_REVISION_1, &mut sd, None)?;
        Ok(LocalDescriptor(sd))
    }
}

struct LocalDescriptor(PSECURITY_DESCRIPTOR);

impl Drop for LocalDescriptor {
    fn drop(&mut self) {
        unsafe { LocalFree(Some(HLOCAL(self.0 .0))) };
    }
}

fn new_event() -> io::Result<Owned> {
    Ok(Owned(unsafe { CreateEventW(None, true, false, PCWSTR::null()) }?))
}

/// A kernel handle closed on drop; the handles here are used from several threads.
struct Owned(HANDLE);

unsafe impl Send for Owned {}
unsafe impl Sync for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    static NEXT: AtomicU32 = AtomicU32::new(0);

    fn unique_name() -> String {
        format!(r"\\.\pipe\WritePilot.UI.test.{}.{}", std::process::id(), NEXT.fetch_add(1, Ordering::SeqCst))
    }

    fn me() -> Expected {
        Expected { pid: std::process::id(), image: std::env::current_exe().unwrap() }
    }

    type Records = Arc<Mutex<Vec<Value>>>;

    fn server(expected: Option<Expected>) -> (Server, String, Records) {
        let name = unique_name();
        let records: Records = Arc::default();
        let sink = records.clone();
        let handler: Handler = Arc::new(|cmd, args| match cmd {
            "echo" => Ok(args),
            "slow" => {
                std::thread::sleep(Duration::from_millis(1500));
                Ok(json!("slow"))
            }
            "fast" => Ok(json!("fast")),
            "rewrite_slow" => {
                std::thread::sleep(Duration::from_millis(500));
                Ok(json!("rewrite_slow"))
            }
            "rewrite_fast" => Ok(json!("rewrite_fast")),
            other => Err(format!("unknown command {other}")),
        });
        let server = Server::start(&name, expected, handler, Arc::new(move |line| sink.lock().unwrap().push(line))).unwrap();
        (server, name, records)
    }

    fn events(records: &Records) -> Vec<String> {
        records.lock().unwrap().iter().filter_map(|r| r["event"].as_str().map(str::to_string)).collect()
    }

    fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
        let start = Instant::now();
        while !f() {
            assert!(start.elapsed() < Duration::from_secs(10), "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    struct Client {
        file: std::fs::File,
        buf: Vec<u8>,
    }

    impl Client {
        fn connect(name: &str) -> Client {
            let start = Instant::now();
            loop {
                match std::fs::OpenOptions::new().read(true).write(true).open(name) {
                    Ok(file) => return Client { file, buf: Vec::new() },
                    // Busy while the server is between two connections.
                    Err(e) => assert!(start.elapsed() < Duration::from_secs(10), "connect {name}: {e}"),
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        fn send(&mut self, frame: Value) -> io::Result<()> {
            let mut bytes = serde_json::to_vec(&frame).unwrap();
            bytes.push(b'\n');
            self.file.write_all(&bytes)
        }

        /// The next frame, `None` when the server closed the connection.
        fn recv(&mut self) -> Option<Value> {
            loop {
                if let Some(line) = take_line(&mut self.buf) {
                    return Some(serde_json::from_slice(&line).unwrap());
                }
                let mut chunk = [0u8; 4096];
                match self.file.read(&mut chunk) {
                    Ok(0) | Err(_) => return None,
                    Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                }
            }
        }

        fn greeted(name: &str) -> Client {
            let mut client = Client::connect(name);
            client.send(json!({"type": "hello", "contract": CONTRACT})).unwrap();
            assert_eq!(client.recv(), Some(json!({"type": "welcome", "contract": 1, "host_pid": std::process::id()})));
            client
        }
    }

    #[test]
    fn frames_are_cut_by_newline_and_calls_and_hellos_are_parsed() {
        let mut buf = b"{\"a\":1}\n{\"b\"".to_vec();
        assert_eq!(take_line(&mut buf), Some(b"{\"a\":1}".to_vec()));
        assert_eq!(take_line(&mut buf), None);
        assert_eq!(buf, b"{\"b\"".to_vec());

        assert_eq!(
            parse_call(&json!({"type": "call", "id": 7, "cmd": "get_state", "args": {"x": 1}})),
            Some((7, "get_state".to_string(), json!({"x": 1})))
        );
        assert_eq!(parse_call(&json!({"type": "call", "id": 8, "cmd": "quit_app"})), Some((8, "quit_app".into(), json!({}))));
        assert_eq!(parse_call(&json!({"type": "call", "cmd": "x"})), None);
        assert_eq!(parse_call(&json!({"type": "event", "id": 1, "cmd": "x"})), None);

        assert_eq!(hello_verdict(&json!({"type": "hello", "contract": 1})), Ok(()));
        assert_eq!(hello_verdict(&json!({"type": "hello", "contract": 2})), Err("contract 2, server 1".into()));
        assert_eq!(hello_verdict(&json!({"type": "hello"})), Err("contract missing, server 1".into()));
        assert_eq!(hello_verdict(&json!({"type": "call", "id": 1})), Err("hello expected".into()));

        assert_eq!(reply_frame(3, Ok(json!(true))), json!({"type": "reply", "id": 3, "ok": true}));
        assert_eq!(reply_frame(4, Err("no".into())), json!({"type": "reply", "id": 4, "err": "no"}));
    }

    #[test]
    fn the_client_check_needs_the_started_pid_and_image() {
        let exe = std::env::current_exe().unwrap();
        let expected = Expected { pid: 10, image: exe.clone() };
        assert!(check_client(None, 10, Some(&exe)).is_err());
        assert!(check_client(Some(&expected), 11, Some(&exe)).is_err());
        assert!(check_client(Some(&expected), 10, Some(Path::new(r"C:\elsewhere\WritePilot.UI.exe"))).is_err());
        assert!(check_client(Some(&expected), 10, None).is_err());
        let upper = PathBuf::from(exe.to_string_lossy().to_uppercase());
        assert_eq!(check_client(Some(&expected), 10, Some(&upper)), Ok(()));
        assert_eq!(image_of(std::process::id()).map(|p| same_path(&p, &exe)), Some(true));
    }

    #[test]
    fn a_call_gets_its_value_an_unknown_command_its_error_and_the_log_no_arguments() {
        let (_server, name, records) = server(Some(me()));
        let mut client = Client::greeted(&name);
        client.send(json!({"type": "call", "id": 1, "cmd": "echo", "args": {"text": "SECRET-USER-TEXT"}})).unwrap();
        assert_eq!(client.recv(), Some(json!({"type": "reply", "id": 1, "ok": {"text": "SECRET-USER-TEXT"}})));
        client.send(json!({"type": "call", "id": 2, "cmd": "nope", "args": {"text": "SECRET-USER-TEXT"}})).unwrap();
        assert_eq!(client.recv(), Some(json!({"type": "reply", "id": 2, "err": "unknown command nope"})));
        wait_until("ui_call_failed", || events(&records).contains(&"ui_call_failed".to_string()));
        let log = records.lock().unwrap().clone();
        assert!(log.iter().any(|r| r == &json!({"event": "ui_call_failed", "cmd": "nope"})), "{log:?}");
        assert!(log.iter().any(|r| r["event"] == "ui_connected"), "{log:?}");
        assert!(!serde_json::to_string(&log).unwrap().contains("SECRET"), "{log:?}");
    }

    #[test]
    fn another_contract_version_or_a_call_before_hello_is_refused() {
        let (_server, name, records) = server(Some(me()));
        let mut client = Client::connect(&name);
        client.send(json!({"type": "hello", "contract": 2})).unwrap();
        assert_eq!(client.recv(), Some(json!({"type": "refused", "reason": "contract 2, server 1"})));
        assert_eq!(client.recv(), None);
        drop(client);

        let mut client = Client::connect(&name);
        client.send(json!({"type": "call", "id": 1, "cmd": "fast"})).unwrap();
        assert_eq!(client.recv(), Some(json!({"type": "refused", "reason": "hello expected"})));
        assert_eq!(client.recv(), None);
        let log = records.lock().unwrap().clone();
        assert!(log.iter().any(|r| r == &json!({"event": "ui_refused", "reason": "contract 2, server 1"})), "{log:?}");
        assert!(!log.iter().any(|r| r["event"] == "ui_connected"), "{log:?}");
    }

    #[test]
    fn a_slow_call_does_not_hold_a_fast_one() {
        let (_server, name, _records) = server(Some(me()));
        let mut client = Client::greeted(&name);
        let start = Instant::now();
        client.send(json!({"type": "call", "id": 1, "cmd": "slow", "args": {}})).unwrap();
        client.send(json!({"type": "call", "id": 2, "cmd": "fast", "args": {}})).unwrap();
        assert_eq!(client.recv(), Some(json!({"type": "reply", "id": 2, "ok": "fast"})));
        assert!(start.elapsed() < Duration::from_millis(1000), "fast waited {:?}", start.elapsed());
        assert_eq!(client.recv(), Some(json!({"type": "reply", "id": 1, "ok": "slow"})));
    }

    #[test]
    fn rewrite_commands_run_in_the_order_they_came() {
        let (_server, name, _records) = server(Some(me()));
        let mut client = Client::greeted(&name);
        client.send(json!({"type": "call", "id": 1, "cmd": "rewrite_slow"})).unwrap();
        client.send(json!({"type": "call", "id": 2, "cmd": "rewrite_fast"})).unwrap();
        client.send(json!({"type": "call", "id": 3, "cmd": "fast"})).unwrap();
        // the other commands do not wait for them
        assert_eq!(client.recv(), Some(json!({"type": "reply", "id": 3, "ok": "fast"})));
        assert_eq!(client.recv(), Some(json!({"type": "reply", "id": 1, "ok": "rewrite_slow"})));
        assert_eq!(client.recv(), Some(json!({"type": "reply", "id": 2, "ok": "rewrite_fast"})));
        assert!(in_order("rewrite_resize") && in_order("rewrite_return_focus") && !in_order("get_state"));
    }

    #[test]
    fn a_client_that_stops_reading_is_dropped_after_the_write_timeout() {
        let (server, name, records) = server(Some(me()));
        let gone = Arc::new(AtomicU32::new(0));
        let seen = gone.clone();
        server.on_gone(Arc::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        }));
        let _client = Client::greeted(&name);
        assert!(server.connected());
        // far more than the pipe buffers: the write blocks while the client does not read
        let start = Instant::now();
        server.emit("state", json!({"big": "x".repeat(4 << 20)}));
        let took = start.elapsed();
        assert!(took >= WRITE_TIMEOUT && took < WRITE_TIMEOUT + Duration::from_millis(1500), "emit took {took:?}");
        assert!(!server.connected());
        assert!(events(&records).contains(&"ui_write_timeout".to_string()));
        wait_until("the gone hook after the timeout", || gone.load(Ordering::SeqCst) == 1);
        let start = Instant::now();
        server.emit("state", json!({}));
        server.quit();
        assert!(start.elapsed() < Duration::from_millis(200), "nothing waits once the client is dropped");
    }

    #[test]
    fn show_waits_for_welcome_and_events_and_quit_reach_the_client() {
        let (server, name, _records) = server(Some(me()));
        server.emit("state", json!({"lost": true}));
        server.show("rewrite", None);
        server.show("main", Some("first"));
        server.show("main", Some("models"));
        assert!(!server.connected());
        let mut client = Client::greeted(&name);
        // one request per window: `main` replaced its own earlier one, not the waiting `rewrite`
        assert_eq!(client.recv(), Some(json!({"type": "show", "window": "rewrite", "step": null})));
        assert_eq!(client.recv(), Some(json!({"type": "show", "window": "main", "step": "models"})));
        assert!(server.connected());
        server.emit("state", json!({"stage": "ready"}));
        assert_eq!(client.recv(), Some(json!({"type": "event", "name": "state", "payload": {"stage": "ready"}})));
        server.show("rewrite", None);
        assert_eq!(client.recv(), Some(json!({"type": "show", "window": "rewrite", "step": null})));
        server.quit();
        assert_eq!(client.recv(), Some(json!({"type": "quit"})));
        drop(client);
        wait_until("disconnect", || !server.connected());
        server.emit("state", json!({}));
        server.quit();
    }

    #[test]
    fn the_gone_hook_runs_when_a_greeted_client_leaves_and_not_for_a_refused_one() {
        let (server, name, _records) = server(Some(me()));
        let count = Arc::new(AtomicU32::new(0));
        let seen = count.clone();
        server.on_gone(Arc::new(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        }));
        let mut refused = Client::connect(&name);
        refused.send(json!({"type": "hello", "contract": 2})).unwrap();
        assert!(matches!(refused.recv(), Some(f) if f["type"] == "refused"));
        assert_eq!(refused.recv(), None);
        drop(refused);
        let client = Client::greeted(&name);
        assert!(server.connected());
        assert_eq!(count.load(Ordering::SeqCst), 0);
        drop(client);
        wait_until("the gone hook", || count.load(Ordering::SeqCst) == 1);
        server.gone();
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_client_with_another_pid_or_image_is_disconnected() {
        let (server, name, records) = server(Some(Expected { pid: 0, image: me().image }));
        let mut client = Client::connect(&name);
        let _ = client.send(json!({"type": "hello", "contract": CONTRACT}));
        assert_eq!(client.recv(), None);
        assert!(!server.connected());
        drop(client);

        server.expect(|| Ok((Expected { pid: std::process::id(), image: PathBuf::from(r"C:\elsewhere\WritePilot.UI.exe") }, ()))).unwrap();
        let mut client = Client::connect(&name);
        let _ = client.send(json!({"type": "hello", "contract": CONTRACT}));
        assert_eq!(client.recv(), None);
        drop(client);
        let rejected = records.lock().unwrap().iter().filter(|r| r["event"] == "ui_client_rejected").count();
        assert_eq!(rejected, 2);

        server.expect(|| Ok((me(), ()))).unwrap();
        let _client = Client::greeted(&name);
        assert!(server.connected());
    }

    /// `contract/messages/`: the frames the server sends and accepts are the samples the window process
    /// is tested with (`host_pid` is this process).
    #[test]
    fn service_frames_are_the_contract_samples() {
        let m: std::collections::BTreeMap<String, Value> = crate::contract_tests::files("messages").into_iter().collect();
        let names: Vec<&str> = m.keys().map(String::as_str).collect();
        assert_eq!(names, ["hello.json", "quit.json", "refused.json", "show.json", "show.rewrite.json", "welcome.json"]);
        let (server, name, _records) = server(Some(me()));

        let mut refused = Client::connect(&name);
        let mut other = m["hello.json"].clone();
        other["contract"] = json!(2);
        refused.send(other).unwrap();
        assert_eq!(refused.recv().as_ref(), Some(&m["refused.json"]));
        assert_eq!(refused.recv(), None);
        drop(refused);

        let mut client = Client::connect(&name);
        client.send(m["hello.json"].clone()).unwrap();
        let mut welcome = m["welcome.json"].clone();
        welcome["host_pid"] = json!(std::process::id());
        assert_eq!(client.recv(), Some(welcome));
        for (window, step, sample) in [("main", Some("models"), "show.json"), ("rewrite", None, "show.rewrite.json")] {
            server.show(window, step);
            assert_eq!(client.recv().as_ref(), Some(&m[sample]));
        }
        server.quit();
        assert_eq!(client.recv().as_ref(), Some(&m["quit.json"]));
    }

    #[test]
    fn a_second_server_with_the_same_name_fails() {
        let (_server, name, _records) = server(None);
        let handler: Handler = Arc::new(|_, _| Ok(Value::Null));
        assert!(Server::start(&name, None, handler, Arc::new(|_| {})).is_err());
    }
}
