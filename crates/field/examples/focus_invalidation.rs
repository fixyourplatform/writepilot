//! Real WinEvent -> FieldReader ordering, only on the Sandbox desktop.
//! cargo run -p writepilot-field --example focus_invalidation
//! Own synthetic EDIT -> own blocked UIA provider -> EDIT, without keyboard input.
//! The provider is left before its lookup completes, so that lookup cannot produce
//! a valid Reading. Focus invalidation must reach the channel while it is blocked.

#[cfg(not(windows))]
fn main() {
    eprintln!("focus_invalidation needs Windows Sandbox");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    match native::run() {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(error) => {
            let _ = std::fs::write(
                "result.json",
                format!(
                    "{{\"passed\":false,\"failure_phase\":\"setup_or_io\",\"error_hresult\":\"{:08X}\",\"diagnostics\":\"focus-diagnostics.jsonl\"}}\n",
                    error.code().0 as u32
                ),
            );
            eprintln!("focus_invalidation: {error}");
            std::process::exit(2);
        }
    }
}

#[cfg(windows)]
mod native {
    use std::{
        io::Write,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicIsize, Ordering},
            mpsc,
        },
        thread,
        time::{Duration, Instant},
    };
    use windows::{
        Win32::{
            Foundation::{E_FAIL, E_NOINTERFACE, HWND, LPARAM, LRESULT, WPARAM},
            System::{
                Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
                Variant::VARIANT,
            },
            UI::{Accessibility::*, Input::KeyboardAndMouse::SetFocus, WindowsAndMessaging::*},
        },
        core::{IUnknown, Result, w},
    };
    use writepilot_field::{FieldEvent, FieldReader};

    const ACTIVATE_A: u32 = WM_APP + 1;
    const ACTIVATE_B: u32 = WM_APP + 2;
    const TEXT: &str = "A synthetic unfinished thought";

    #[derive(Default)]
    struct State {
        a: AtomicIsize,
        edit: AtomicIsize,
        b: AtomicIsize,
        block: AtomicBool,
        queried: AtomicBool,
        release: AtomicBool,
        query_timed_out: AtomicBool,
    }
    impl State {
        fn a(&self) -> HWND {
            HWND(self.a.load(Ordering::Acquire) as *mut _)
        }
        fn edit(&self) -> HWND {
            HWND(self.edit.load(Ordering::Acquire) as *mut _)
        }
        fn b(&self) -> HWND {
            HWND(self.b.load(Ordering::Acquire) as *mut _)
        }
    }

    fn checkpoint(phase: &str, data: &str) -> Result<()> {
        let line = format!("{{\"phase\":\"{phase}\",\"data\":{data}}}\n");
        print!("{line}");
        let _ = std::io::stdout().flush();
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open("focus-diagnostics.jsonl")
            .map_err(|_| windows::core::Error::from_hresult(E_FAIL))?;
        file.write_all(line.as_bytes())
            .map_err(|_| windows::core::Error::from_hresult(E_FAIL))
    }

    fn native_focus(state: &State) -> String {
        let foreground = unsafe { GetForegroundWindow() };
        let mut gui = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let thread = unsafe { GetWindowThreadProcessId(foreground, None) };
        let gui_ok = thread != 0 && unsafe { GetGUIThreadInfo(thread, &mut gui) }.is_ok();
        format!(
            "{{\"foreground\":{},\"focus\":{},\"gui_ok\":{gui_ok},\"foreground_a\":{},\"foreground_b\":{},\"focus_edit\":{},\"focus_b\":{},\"source_visible\":{},\"edit_visible\":{}}}",
            foreground.0 as isize,
            gui.hwndFocus.0 as isize,
            foreground == state.a(),
            foreground == state.b(),
            gui_ok && gui.hwndFocus == state.edit(),
            gui_ok && gui.hwndFocus == state.b(),
            unsafe { IsWindowVisible(state.a()) }.as_bool(),
            unsafe { IsWindowVisible(state.edit()) }.as_bool()
        )
    }

    fn reading_metadata(state: &State, reading: &writepilot_field::Reading) -> String {
        let context = format!("{}{}", reading.field.before, reading.field.after);
        format!(
            "{{\"seq\":{},\"at_ms\":{},\"foreground_a\":{},\"foreground_b\":{},\"focus_edit\":{},\"readable\":{},\"password\":{},\"read_only\":{},\"level\":\"{:?}\",\"before_utf16\":{},\"after_utf16\":{},\"selected_utf16\":{},\"synthetic_context_exact\":{},\"synthetic_context_after_trailing_breaks\":{},\"total_ms\":{},\"native_focus\":{}}}",
            reading.seq,
            reading.at_ms,
            reading.target.foreground == state.a().0 as isize,
            reading.target.foreground == state.b().0 as isize,
            reading.target.focus == state.edit().0 as isize,
            reading.field.readable,
            reading.field.password,
            reading.field.read_only,
            reading.level,
            reading.field.before.encode_utf16().count(),
            reading.field.after.encode_utf16().count(),
            reading.field.selected.encode_utf16().count(),
            context == TEXT,
            context.trim_end_matches(['\r', '\n']) == TEXT,
            reading.timings.total_ms,
            native_focus(state)
        )
    }

    fn initial_failure(
        phase: &str,
        state: &State,
        readings: usize,
        barriers: usize,
    ) -> Result<bool> {
        let json = format!(
            "{{\"passed\":false,\"failure_phase\":\"{phase}\",\"initial_edit_readable\":false,\"initial_readings\":{readings},\"initial_focus_barriers\":{barriers},\"native_focus\":{},\"diagnostics\":\"focus-diagnostics.jsonl\",\"keyboard_input\":false,\"foreign_windows\":false}}\n",
            native_focus(state)
        );
        std::fs::write("result.json", &json)
            .map_err(|_| windows::core::Error::from_hresult(E_FAIL))?;
        println!("{json}");
        Ok(false)
    }

    #[windows::core::implement(IRawElementProviderSimple)]
    struct SlowProvider {
        state: Arc<State>,
    }
    impl IRawElementProviderSimple_Impl for SlowProvider_Impl {
        fn ProviderOptions(&self) -> Result<ProviderOptions> {
            Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
        }
        fn GetPatternProvider(&self, _id: UIA_PATTERN_ID) -> Result<IUnknown> {
            Err(E_NOINTERFACE.into())
        }
        fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> {
            if self.state.block.load(Ordering::Acquire)
                && unsafe { GetForegroundWindow() } == self.state.b()
            {
                self.state.queried.store(true, Ordering::Release);
                let deadline = Instant::now() + Duration::from_secs(5);
                while !self.state.release.load(Ordering::Acquire) && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(5));
                }
                if !self.state.release.load(Ordering::Acquire) {
                    self.state.query_timed_out.store(true, Ordering::Release);
                }
            }
            Ok(if id == UIA_ControlTypePropertyId {
                UIA_EditControlTypeId.0.into()
            } else if id == UIA_AutomationIdPropertyId {
                "writepilot-blocked-focus-provider".into()
            } else if id == UIA_IsPasswordPropertyId {
                false.into()
            } else if id == UIA_IsKeyboardFocusablePropertyId
                || id == UIA_HasKeyboardFocusPropertyId
                || id == UIA_IsEnabledPropertyId
                || id == UIA_IsControlElementPropertyId
                || id == UIA_IsContentElementPropertyId
            {
                true.into()
            } else {
                VARIANT::default()
            })
        }
        fn HostRawElementProvider(&self) -> Result<IRawElementProviderSimple> {
            unsafe { UiaHostProviderFromHwnd(self.state.b()) }
        }
    }

    struct HostData {
        state: Arc<State>,
    }
    struct ProviderData {
        provider: IRawElementProviderSimple,
    }
    unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if msg == ACTIVATE_A || msg == ACTIVATE_B {
            let data = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const HostData;
            if let Some(data) = unsafe { data.as_ref() } {
                let (window, focus) = if msg == ACTIVATE_A {
                    (data.state.a(), data.state.edit())
                } else {
                    (data.state.b(), data.state.b())
                };
                unsafe {
                    let _ = ShowWindow(window, SW_SHOW);
                    let _ = SetForegroundWindow(window);
                    let _ = SetFocus(Some(focus));
                }
            }
            return LRESULT(0);
        }
        if msg == WM_DESTROY {
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }
    unsafe extern "system" fn provider_proc(
        hwnd: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
    ) -> LRESULT {
        if msg == WM_GETOBJECT && lp.0 == UiaRootObjectId as isize {
            let data = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ProviderData;
            if let Some(data) = unsafe { data.as_ref() } {
                return unsafe { UiaReturnRawElementProvider(hwnd, wp, lp, &data.provider) };
            }
        }
        if msg == WM_DESTROY {
            unsafe {
                UiaReturnRawElementProvider(hwnd, WPARAM(0), LPARAM(0), None);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    struct Host {
        state: Arc<State>,
        thread: Option<thread::JoinHandle<()>>,
    }
    impl Host {
        fn start() -> Result<Self> {
            let state = Arc::new(State::default());
            let ui_state = state.clone();
            let (tx, rx) = mpsc::channel();
            let thread = thread::spawn(move || {
                let setup = (|| -> Result<_> {
                    unsafe {
                        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
                    }
                    let classes: [(windows::core::PCWSTR, WNDPROC); 2] = [
                        (w!("WritePilotFocusSource"), Some(host_proc)),
                        (w!("WritePilotFocusSlow"), Some(provider_proc)),
                    ];
                    for (class, procedure) in classes {
                        if unsafe {
                            RegisterClassW(&WNDCLASSW {
                                lpszClassName: class,
                                lpfnWndProc: procedure,
                                ..Default::default()
                            })
                        } == 0
                        {
                            return Err(windows::core::Error::from_thread());
                        }
                    }
                    let a = unsafe {
                        CreateWindowExW(
                            WINDOW_EX_STYLE::default(),
                            w!("WritePilotFocusSource"),
                            w!("WritePilot synthetic focus source"),
                            WS_OVERLAPPEDWINDOW,
                            100,
                            100,
                            620,
                            220,
                            None,
                            None,
                            None,
                            None,
                        )?
                    };
                    ui_state.a.store(a.0 as isize, Ordering::Release);
                    let edit = unsafe {
                        CreateWindowExW(
                            WINDOW_EX_STYLE::default(),
                            w!("EDIT"),
                            w!("A synthetic unfinished thought"),
                            WS_CHILD | WS_VISIBLE | WS_TABSTOP,
                            20,
                            30,
                            540,
                            80,
                            Some(a),
                            None,
                            None,
                            None,
                        )?
                    };
                    ui_state.edit.store(edit.0 as isize, Ordering::Release);
                    let b = unsafe {
                        CreateWindowExW(
                            WINDOW_EX_STYLE::default(),
                            w!("WritePilotFocusSlow"),
                            w!("WritePilot synthetic unavailable provider"),
                            WS_OVERLAPPEDWINDOW,
                            780,
                            100,
                            500,
                            220,
                            None,
                            None,
                            None,
                            None,
                        )?
                    };
                    ui_state.b.store(b.0 as isize, Ordering::Release);
                    let host = Box::new(HostData {
                        state: ui_state.clone(),
                    });
                    let provider = Box::new(ProviderData {
                        provider: SlowProvider {
                            state: ui_state.clone(),
                        }
                        .into(),
                    });
                    unsafe {
                        SetWindowLongPtrW(a, GWLP_USERDATA, (&*host as *const HostData) as isize);
                        SetWindowLongPtrW(
                            b,
                            GWLP_USERDATA,
                            (&*provider as *const ProviderData) as isize,
                        );
                        let _ = ShowWindow(a, SW_SHOW);
                        let _ = SetForegroundWindow(a);
                        let _ = SetFocus(Some(edit));
                    }
                    Ok((host, provider))
                })();
                match setup {
                    Ok((host, provider)) => {
                        let _ = tx.send(Ok(()));
                        let mut message = MSG::default();
                        while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
                            unsafe {
                                let _ = TranslateMessage(&message);
                                DispatchMessageW(&message);
                            }
                        }
                        unsafe {
                            let _ = DestroyWindow(ui_state.b());
                            let _ = DestroyWindow(ui_state.a());
                        }
                        drop((provider, host));
                    }
                    Err(error) => {
                        let _ = tx.send(Err(error.code()));
                    }
                }
                unsafe {
                    CoUninitialize();
                }
            });
            rx.recv_timeout(Duration::from_secs(5))
                .map_err(|_| windows::core::Error::from_hresult(E_FAIL))?
                .map_err(windows::core::Error::from_hresult)?;
            Ok(Self {
                state,
                thread: Some(thread),
            })
        }
        fn activate(&self, message: u32) -> Result<()> {
            unsafe { PostMessageW(Some(self.state.a()), message, WPARAM(0), LPARAM(0)) }
        }
    }
    impl Drop for Host {
        fn drop(&mut self) {
            self.state.release.store(true, Ordering::Release);
            unsafe {
                let _ = PostMessageW(Some(self.state.a()), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    pub fn run() -> Result<bool> {
        checkpoint("start", "{}")?;
        let host = Host::start()?;
        checkpoint("host_ready", &native_focus(&host.state))?;
        host.activate(ACTIVATE_A)?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let foreground = unsafe { GetForegroundWindow() };
            let mut gui = GUITHREADINFO {
                cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            let thread = unsafe { GetWindowThreadProcessId(foreground, None) };
            if foreground == host.state.a()
                && thread != 0
                && unsafe { GetGUIThreadInfo(thread, &mut gui) }.is_ok()
                && gui.hwndFocus == host.state.edit()
            {
                break;
            }
            if Instant::now() >= deadline {
                return initial_failure("initial_native_focus", &host.state, 0, 0);
            }
            thread::sleep(Duration::from_millis(10));
        }
        checkpoint("initial_native_focus_ready", &native_focus(&host.state))?;
        let (reader, events) = FieldReader::start_with_events();
        reader.read_now(); // Only the initial valid EDIT is requested explicitly.
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut initial_readings = 0usize;
        let mut initial_barriers = 0usize;
        let mut next_wait_checkpoint = Instant::now() + Duration::from_secs(1);
        let valid_seq = loop {
            if Instant::now() >= deadline {
                return initial_failure(
                    "initial_edit_reading",
                    &host.state,
                    initial_readings,
                    initial_barriers,
                );
            }
            match events.recv_timeout(Duration::from_millis(100)) {
                Ok(FieldEvent::Reading(reading)) => {
                    initial_readings += 1;
                    checkpoint("initial_reading", &reading_metadata(&host.state, &reading))?;
                    if reading.target.focus == host.state.edit().0 as isize
                        && reading.field.readable
                        && format!("{}{}", reading.field.before, reading.field.after) == TEXT
                    {
                        break reading.seq;
                    }
                }
                Ok(FieldEvent::FocusChanged { seq }) => {
                    initial_barriers += 1;
                    checkpoint("initial_focus_barrier", &format!("{{\"seq\":{seq}}}"))?;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return initial_failure(
                        "reader_disconnected",
                        &host.state,
                        initial_readings,
                        initial_barriers,
                    );
                }
                _ => {}
            }
            if Instant::now() >= next_wait_checkpoint {
                checkpoint(
                    "initial_wait",
                    &format!(
                        "{{\"readings\":{initial_readings},\"barriers\":{initial_barriers},\"native_focus\":{}}}",
                        native_focus(&host.state)
                    ),
                )?;
                next_wait_checkpoint = Instant::now() + Duration::from_secs(1);
            }
        };
        checkpoint(
            "initial_edit_confirmed",
            &format!("{{\"seq\":{valid_seq}}}"),
        )?;
        while events.try_recv().is_ok() {}
        host.state.block.store(true, Ordering::Release);
        host.activate(ACTIVATE_B)?;
        checkpoint(
            "blocked_provider_focus_requested",
            &native_focus(&host.state),
        )?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut barrier = None;
        let mut b_readings = 0usize;
        while Instant::now() < deadline
            && !(barrier.is_some() && host.state.queried.load(Ordering::Acquire))
        {
            match events.recv_timeout(Duration::from_millis(10)) {
                Ok(FieldEvent::FocusChanged { seq }) if seq > valid_seq => barrier = Some(seq),
                Ok(FieldEvent::Reading(reading))
                    if reading.target.foreground == host.state.b().0 as isize =>
                {
                    b_readings += 1
                }
                _ => {}
            }
        }
        let provider_queried = host.state.queried.load(Ordering::Acquire);
        let barrier_while_blocked =
            barrier.is_some() && provider_queried && !host.state.release.load(Ordering::Acquire);
        checkpoint(
            "blocked_provider_observed",
            &format!(
                "{{\"barrier_received\":{},\"provider_queried\":{provider_queried},\"stale_readings\":{b_readings},\"native_focus\":{}}}",
                barrier.is_some(),
                native_focus(&host.state)
            ),
        )?;
        // Leave B while its property call is blocked: read() must reject that old
        // target even though no keyboard event or replacement Reading authorized it.
        host.activate(ACTIVATE_A)?;
        let deadline = Instant::now() + Duration::from_secs(2);
        while unsafe { GetForegroundWindow() } != host.state.a() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        let left_before_release = unsafe { GetForegroundWindow() } == host.state.a();
        host.state.release.store(true, Ordering::Release);
        checkpoint(
            "provider_released_after_leaving",
            &native_focus(&host.state),
        )?;
        let deadline = Instant::now() + Duration::from_secs(6);
        let mut recovered = false;
        while Instant::now() < deadline && !recovered {
            if let Ok(FieldEvent::Reading(reading)) =
                events.recv_timeout(Duration::from_millis(100))
            {
                checkpoint("recovery_reading", &reading_metadata(&host.state, &reading))?;
                if reading.target.foreground == host.state.b().0 as isize {
                    b_readings += 1;
                }
                recovered = reading.seq > barrier.unwrap_or(valid_seq)
                    && reading.target.focus == host.state.edit().0 as isize
                    && reading.field.readable;
            }
        }
        drop(reader);
        let deadline = Instant::now() + Duration::from_secs(3);
        let stopped = loop {
            match events.recv_timeout(Duration::from_millis(100)) {
                Err(mpsc::RecvTimeoutError::Disconnected) => break true,
                _ if Instant::now() >= deadline => break false,
                _ => {}
            }
        };
        let query_timeout = host.state.query_timed_out.load(Ordering::Acquire);
        let passed = barrier_while_blocked
            && left_before_release
            && b_readings == 0
            && recovered
            && stopped
            && !query_timeout;
        let json = format!(
            "{{\"passed\":{passed},\"initial_edit_readable\":true,\"focus_barrier_received_while_provider_blocked\":{barrier_while_blocked},\"provider_queried\":{provider_queried},\"left_before_lookup_release\":{left_before_release},\"stale_provider_readings\":{b_readings},\"fresh_edit_recovered\":{recovered},\"reader_stopped\":{stopped},\"provider_timed_out\":{query_timeout},\"keyboard_input\":false,\"foreign_windows\":false}}\n"
        );
        std::fs::write("result.json", &json)
            .map_err(|_| windows::core::Error::from_hresult(E_FAIL))?;
        println!("{json}");
        Ok(passed)
    }
}
