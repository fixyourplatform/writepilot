//! Start and watch the window process `<install>\ui\WritePilot.UI.exe --pipe <name>`.
//!
//! - [`UiProcess::ensure_running`] starts it when it is not running (one instance) and makes its PID and image the
//!   client the pipe server accepts ([`ipc::Server::expect`]); the environment, `WRITEPILOT_UI_STEP` included, is
//!   inherited.
//! - [`UiProcess::stop`] (on the way out): a window process that did not exit within the grace after
//!   `quit`, or got no `quit` at all (still starting, not connected), is terminated, so the update helper that waits for
//!   the install folder to be free does not give up after 30 s.
//! - A thread waits for the exit and logs `{"event":"ui_exit","code":N}` (`null` when Windows gives none), runs the
//!   server's gone hook ([`ipc::Server::gone`]: a process that died before it connected leaves no broken pipe); the next
//!   `ensure_running` starts it again. The main process keeps suggesting meanwhile: nothing here touches the runtime.
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

use crate::ipc::{self, Expected};

/// How long a window process may take to exit after `quit`: it shows its closing message for 1.5 s first.
pub const QUIT_GRACE: Duration = Duration::from_secs(3);

/// `<install>\ui\WritePilot.UI.exe`.
pub fn ui_exe(install: &Path) -> PathBuf {
    install.join("ui").join("WritePilot.UI.exe")
}

pub struct UiProcess {
    exe: PathBuf,
    /// `--pipe <name>`.
    args: Vec<String>,
    server: ipc::Server,
    log: ipc::Log,
    /// PID of the running window process, cleared by the waiter when it exits.
    running: Arc<Mutex<Option<u32>>>,
}

impl UiProcess {
    pub fn new(install: &Path, pipe: &str, server: ipc::Server, log: ipc::Log) -> UiProcess {
        UiProcess { exe: ui_exe(install), args: vec!["--pipe".into(), pipe.to_string()], server, log, running: Arc::default() }
    }

    /// The PID of the window process, started now if it was not running.
    pub fn ensure_running(&self) -> io::Result<u32> {
        let mut running = self.running.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(pid) = *running {
            return Ok(pid);
        }
        let started = self.server.expect(|| {
            let child = Command::new(&self.exe).args(&self.args).spawn()?;
            Ok((Expected { pid: child.id(), image: self.exe.clone() }, child))
        });
        let mut child = match started {
            Ok(child) => child,
            Err(e) => {
                (self.log)(json!({"event": "ui_start_failed", "error": e.to_string()}));
                return Err(e);
            }
        };
        let pid = child.id();
        *running = Some(pid);
        (self.log)(json!({"event": "ui_start", "pid": pid}));
        let (slot, log, server) = (self.running.clone(), self.log.clone(), self.server.clone());
        std::thread::Builder::new().name("ui-wait".into()).spawn(move || {
            // Windows exit codes are u32 (a crash is 0xC0000005 = 3221225477); std hands them out as i32.
            let code = child.wait().ok().and_then(|s| s.code()).map(|c| c as u32);
            log(json!({"event": "ui_exit", "code": code}));
            // before the slot is free: no next window process can report a window the hook would then forget
            server.gone();
            let mut slot = slot.lock().unwrap_or_else(|p| p.into_inner());
            if *slot == Some(pid) {
                *slot = None;
            }
        })?;
        Ok(pid)
    }

    pub fn pid(&self) -> Option<u32> {
        *self.running.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Waits up to `grace` for the window process to exit (`quit` was delivered; `Duration::ZERO` when it was not), then
    /// terminates it and logs `ui_terminated`. Returns once it is gone or after one more second.
    pub fn stop(&self, grace: Duration) {
        let gone = |limit: Duration| {
            let start = Instant::now();
            while self.pid().is_some() {
                if start.elapsed() >= limit {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            true
        };
        if gone(grace) {
            return;
        }
        let Some(pid) = self.pid() else { return };
        // While the slot holds the PID the waiter thread holds the process handle, so the PID is not reused meanwhile.
        // SAFETY: plain calls; the handle is closed below.
        let terminated = unsafe {
            match OpenProcess(PROCESS_TERMINATE, false, pid) {
                Ok(h) => {
                    let done = TerminateProcess(h, 1).is_ok();
                    let _ = CloseHandle(h);
                    done
                }
                Err(_) => false,
            }
        };
        (self.log)(json!({"event": "ui_terminated", "pid": pid, "ok": terminated}));
        gone(Duration::from_secs(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::time::{Duration, Instant};

    #[test]
    fn the_window_process_is_started_its_exit_logged_and_started_again() {
        let install = std::env::temp_dir().join(format!("writepilot-ui-process-{}", std::process::id()));
        std::fs::create_dir_all(install.join("ui")).unwrap();
        // whoami rejects `--pipe` and exits at once with a non-zero code: a real process that ends by itself.
        let system = PathBuf::from(std::env::var("SystemRoot").unwrap()).join("System32").join("whoami.exe");
        std::fs::copy(system, ui_exe(&install)).unwrap();

        let name = format!(r"\\.\pipe\WritePilot.UI.test.ui.{}", std::process::id());
        let records: Arc<Mutex<Vec<Value>>> = Arc::default();
        let sink = records.clone();
        let log: ipc::Log = Arc::new(move |line| sink.lock().unwrap().push(line));
        let server = ipc::Server::start(&name, None, Arc::new(|_, _| Ok(Value::Null)), log.clone()).unwrap();
        let gone = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let seen = gone.clone();
        server.on_gone(Arc::new(move || {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }));
        let ui = UiProcess::new(&install, &name, server.clone(), log);

        let exits = || records.lock().unwrap().iter().filter(|r| r["event"] == "ui_exit").cloned().collect::<Vec<_>>();
        let first = ui.ensure_running().unwrap();
        assert_eq!(server.expected_pid(), Some(first));
        let start = Instant::now();
        while exits().is_empty() || ui.pid().is_some() {
            assert!(start.elapsed() < Duration::from_secs(10), "no ui_exit: {:?}", records.lock().unwrap());
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(gone.load(std::sync::atomic::Ordering::SeqCst), 1, "the exit runs the gone hook");
        let code = exits()[0]["code"].as_u64();
        assert!(matches!(code, Some(c) if c != 0), "{:?}", exits());

        let second = ui.ensure_running().unwrap();
        assert_ne!(second, first);
        assert_eq!(server.expected_pid(), Some(second));

        // a process that does not exit by itself and was not connected: stop terminates it
        let ping = PathBuf::from(std::env::var("SystemRoot").unwrap()).join("System32").join("PING.EXE");
        // its own folder: the second whoami above may still hold its file
        let stuck_install = install.join("stuck");
        std::fs::create_dir_all(stuck_install.join("ui")).unwrap();
        std::fs::copy(ping, ui_exe(&stuck_install)).unwrap();
        let mut stuck = UiProcess::new(&stuck_install, &name, server.clone(), ui.log.clone());
        stuck.args = vec!["-n".into(), "60".into(), "127.0.0.1".into()];
        stuck.ensure_running().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(stuck.pid().is_some(), "ping runs for a minute");
        let start = Instant::now();
        stuck.stop(Duration::from_millis(200));
        assert!(stuck.pid().is_none(), "terminated");
        assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
        assert!(records.lock().unwrap().iter().any(|r| r["event"] == "ui_terminated" && r["ok"] == true), "{:?}", records.lock().unwrap());
        // nothing running: stop returns at once
        let start = Instant::now();
        stuck.stop(QUIT_GRACE);
        assert!(start.elapsed() < Duration::from_millis(100));

        let missing = UiProcess::new(&install.join("absent"), &name, server, Arc::new(|_| {}));
        assert!(missing.ensure_running().is_err());
        assert!(!missing.pid().is_some());
        let _ = std::fs::remove_dir_all(&install);
    }
}
