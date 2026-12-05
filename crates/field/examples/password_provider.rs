//! Native password-property boundary, only on the Sandbox desktop:
//! cargo run -p writepilot-field --example password_provider
//! Each case creates a new HWND/provider and runs the real FieldReader. Only synthetic
//! text exists in this provider. No UIA text read is used to prepare the oracle.
//!
//! UIA may substitute defaults with GetCurrentPropertyValue. Ex(..., true) suppresses
//! those defaults; VT_EMPTY can still delegate to a host provider, unlike reserved
//! NotSupported. See the corresponding Microsoft Learn GetCurrentPropertyValueEx and
//! IRawElementProviderSimple::GetPropertyValue documentation.

#[cfg(not(windows))]
fn main() {
    eprintln!("password_provider needs Windows Sandbox");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    match native::run() {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(error) => {
            eprintln!("password_provider: {error}");
            std::process::exit(1);
        }
    }
}

#[cfg(windows)]
mod native {
    use std::{
        ffi::c_void,
        sync::{
            Arc, Mutex,
            atomic::{AtomicIsize, AtomicUsize, Ordering},
            mpsc,
        },
        thread,
        time::{Duration, Instant},
    };
    use windows::{
        Win32::{
            Foundation::{
                E_ACCESSDENIED, E_FAIL, E_INVALIDARG, E_NOINTERFACE, E_OUTOFMEMORY, HWND, LPARAM,
                LRESULT, RECT, WPARAM,
            },
            System::{
                Com::{
                    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                    CoUninitialize, SAFEARRAY,
                },
                Ole::{SafeArrayCreateVector, SafeArrayDestroy, SafeArrayPutElement},
                Variant::{VARIANT, VT_BOOL, VT_R8, VT_UNKNOWN},
            },
            UI::{Accessibility::*, Input::KeyboardAndMouse::SetFocus, WindowsAndMessaging::*},
        },
        core::{BOOL, BSTR, Error, HRESULT, IUnknown, IUnknownImpl, Interface, Ref, Result, w},
    };

    const BEFORE: &str = "synthetic before ";
    const AFTER: &str = "synthetic after";
    const TEXT: &str = "synthetic before synthetic after";

    #[derive(Clone, Copy)]
    enum Mode {
        False,
        True,
        Empty,
        NotSupported,
        Failure,
    }
    impl Mode {
        fn name(self) -> &'static str {
            match self {
                Self::False => "explicit_false",
                Self::True => "explicit_true",
                Self::Empty => "omitted_vt_empty",
                Self::NotSupported => "reserved_not_supported",
                Self::Failure => "provider_e_fail",
            }
        }
        fn property(self) -> Result<VARIANT> {
            match self {
                Self::False => Ok(false.into()),
                Self::True => Ok(true.into()),
                Self::Empty => Ok(VARIANT::default()),
                Self::NotSupported => unsupported(),
                Self::Failure => Err(E_FAIL.into()),
            }
        }
    }

    fn unsupported() -> Result<VARIANT> {
        unsafe { UiaGetReservedNotSupportedValue().map(VARIANT::from) }
    }
    fn unsupported_operation<T>() -> Result<T> {
        Err(HRESULT(UIA_E_NOTSUPPORTED as i32).into())
    }

    struct State {
        hwnd: AtomicIsize,
        mode: Mode,
        document: bool,
        id: String,
        text_calls: AtomicUsize,
        value_calls: AtomicUsize,
        password_calls: AtomicUsize,
        selection: Mutex<(usize, usize)>,
    }
    impl State {
        fn hwnd(&self) -> HWND {
            HWND(self.hwnd.load(Ordering::SeqCst) as *mut c_void)
        }
        fn range(self: &Arc<Self>, start: usize, end: usize) -> ITextRangeProvider {
            TextRange {
                state: self.clone(),
                endpoints: Mutex::new((start, end)),
            }
            .into()
        }
        fn simple(self: &Arc<Self>) -> IRawElementProviderSimple {
            Provider {
                state: self.clone(),
            }
            .into()
        }
    }

    #[windows::core::implement(IRawElementProviderSimple, ITextProvider, IValueProvider)]
    struct Provider {
        state: Arc<State>,
    }
    impl IRawElementProviderSimple_Impl for Provider_Impl {
        fn ProviderOptions(&self) -> Result<ProviderOptions> {
            Ok(ProviderOptions_ServerSideProvider | ProviderOptions_UseComThreading)
        }
        fn GetPatternProvider(&self, id: UIA_PATTERN_ID) -> Result<IUnknown> {
            if id == UIA_TextPatternId {
                self.to_interface::<ITextProvider>().cast()
            } else if self.state.document && id == UIA_ValuePatternId {
                self.to_interface::<IValueProvider>().cast()
            } else {
                Err(E_NOINTERFACE.into())
            }
        }
        fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> Result<VARIANT> {
            if id == UIA_IsPasswordPropertyId {
                self.state.password_calls.fetch_add(1, Ordering::SeqCst);
                return self.state.mode.property();
            }
            Ok(if id == UIA_ControlTypePropertyId {
                if self.state.document {
                    UIA_DocumentControlTypeId.0.into()
                } else {
                    UIA_EditControlTypeId.0.into()
                }
            } else if id == UIA_AutomationIdPropertyId {
                self.state.id.as_str().into()
            } else if id == UIA_NamePropertyId {
                "".into()
            } else if id == UIA_ClassNamePropertyId {
                "WritePilotPasswordFixture".into()
            } else if id == UIA_FrameworkIdPropertyId {
                "WritePilotFixture".into()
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
            unsafe { UiaHostProviderFromHwnd(self.state.hwnd()) }
        }
    }
    impl IValueProvider_Impl for Provider_Impl {
        fn Value(&self) -> Result<BSTR> {
            self.state.value_calls.fetch_add(1, Ordering::SeqCst);
            Ok(BSTR::from(TEXT))
        }
        fn IsReadOnly(&self) -> Result<BOOL> {
            Ok(BOOL(1))
        }
        fn SetValue(&self, _value: &windows::core::PCWSTR) -> Result<()> {
            Err(E_ACCESSDENIED.into())
        }
    }
    impl ITextProvider_Impl for Provider_Impl {
        fn GetSelection(&self) -> Result<*mut SAFEARRAY> {
            let (start, end) = *self.state.selection.lock().unwrap();
            range_array(&self.state.range(start, end))
        }
        fn GetVisibleRanges(&self) -> Result<*mut SAFEARRAY> {
            range_array(&self.DocumentRange()?)
        }
        fn RangeFromChild(
            &self,
            _child: Ref<IRawElementProviderSimple>,
        ) -> Result<ITextRangeProvider> {
            // This leaf has no child elements; the reader must use DocumentRange.
            Err(E_INVALIDARG.into())
        }
        fn RangeFromPoint(&self, point: &UiaPoint) -> Result<ITextRangeProvider> {
            let mut rect = RECT::default();
            unsafe { GetWindowRect(self.state.hwnd(), &mut rect)? };
            let offset =
                (((point.x - f64::from(rect.left + 10)) / 8.0).max(0.0) as usize).min(TEXT.len());
            Ok(self.state.range(offset, offset))
        }
        fn DocumentRange(&self) -> Result<ITextRangeProvider> {
            Ok(self.state.range(0, TEXT.len()))
        }
        fn SupportedTextSelection(&self) -> Result<SupportedTextSelection> {
            Ok(SupportedTextSelection_Single)
        }
    }

    fn range_array(range: &ITextRangeProvider) -> Result<*mut SAFEARRAY> {
        let array = unsafe { SafeArrayCreateVector(VT_UNKNOWN, 0, 1) };
        if array.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        // VT_UNKNOWN elements take the interface pointer, not a pointer to that pointer.
        if let Err(error) = unsafe { SafeArrayPutElement(array, &0, range.as_raw()) } {
            unsafe {
                let _ = SafeArrayDestroy(array);
            }
            return Err(error);
        }
        Ok(array)
    }
    fn doubles(values: &[f64]) -> Result<*mut SAFEARRAY> {
        let array = unsafe { SafeArrayCreateVector(VT_R8, 0, values.len() as u32) };
        if array.is_null() {
            return Err(E_OUTOFMEMORY.into());
        }
        for (i, value) in values.iter().enumerate() {
            if let Err(error) =
                unsafe { SafeArrayPutElement(array, &(i as i32), (value as *const f64).cast()) }
            {
                unsafe {
                    let _ = SafeArrayDestroy(array);
                }
                return Err(error);
            }
        }
        Ok(array)
    }

    #[windows::core::implement(ITextRangeProvider)]
    struct TextRange {
        state: Arc<State>,
        endpoints: Mutex<(usize, usize)>,
    }
    impl TextRange {
        fn position(&self, endpoint: TextPatternRangeEndpoint) -> usize {
            let range = self.endpoints.lock().unwrap();
            if endpoint == TextPatternRangeEndpoint_Start {
                range.0
            } else {
                range.1
            }
        }
        fn set_position(&self, endpoint: TextPatternRangeEndpoint, value: usize) {
            let mut range = self.endpoints.lock().unwrap();
            if endpoint == TextPatternRangeEndpoint_Start {
                range.0 = value;
                range.1 = range.1.max(value);
            } else {
                range.1 = value;
                range.0 = range.0.min(value);
            }
        }
        fn target_position(
            &self,
            target: Ref<ITextRangeProvider>,
            endpoint: TextPatternRangeEndpoint,
        ) -> Result<usize> {
            let target = target.ok()?.cast_object_ref::<TextRange>()?;
            if !Arc::ptr_eq(&self.state, &target.state) {
                return Err(E_INVALIDARG.into());
            }
            Ok(target.position(endpoint))
        }
    }
    impl ITextRangeProvider_Impl for TextRange_Impl {
        fn Clone(&self) -> Result<ITextRangeProvider> {
            let (start, end) = *self.endpoints.lock().unwrap();
            Ok(self.state.range(start, end))
        }
        fn Compare(&self, other: Ref<ITextRangeProvider>) -> Result<BOOL> {
            let other = other.ok()?.cast_object_ref::<TextRange>()?;
            let ours = *self.endpoints.lock().unwrap();
            let theirs = *other.endpoints.lock().unwrap();
            Ok((Arc::ptr_eq(&self.state, &other.state) && ours == theirs).into())
        }
        fn CompareEndpoints(
            &self,
            endpoint: TextPatternRangeEndpoint,
            other: Ref<ITextRangeProvider>,
            other_endpoint: TextPatternRangeEndpoint,
        ) -> Result<i32> {
            Ok(
                self.position(endpoint) as i32
                    - self.target_position(other, other_endpoint)? as i32,
            )
        }
        fn ExpandToEnclosingUnit(&self, unit: TextUnit) -> Result<()> {
            if unit == TextUnit_Character {
                let start = self
                    .position(TextPatternRangeEndpoint_Start)
                    .min(TEXT.len() - 1);
                *self.endpoints.lock().unwrap() = (start, start + 1);
            } else {
                *self.endpoints.lock().unwrap() = (0, TEXT.len());
            }
            Ok(())
        }
        fn FindAttribute(
            &self,
            _id: UIA_TEXTATTRIBUTE_ID,
            _value: &VARIANT,
            _backward: BOOL,
        ) -> Result<ITextRangeProvider> {
            unsupported_operation()
        }
        fn FindText(
            &self,
            _text: &BSTR,
            _backward: BOOL,
            _ignore_case: BOOL,
        ) -> Result<ITextRangeProvider> {
            unsupported_operation()
        }
        fn GetAttributeValue(&self, _id: UIA_TEXTATTRIBUTE_ID) -> Result<VARIANT> {
            unsupported()
        }
        fn GetBoundingRectangles(&self) -> Result<*mut SAFEARRAY> {
            let (start, end) = *self.endpoints.lock().unwrap();
            let mut rect = RECT::default();
            unsafe { GetWindowRect(self.state.hwnd(), &mut rect)? };
            doubles(&[
                f64::from(rect.left + 10) + start as f64 * 8.0,
                f64::from(rect.top + 40),
                (end - start) as f64 * 8.0,
                20.0,
            ])
        }
        fn GetEnclosingElement(&self) -> Result<IRawElementProviderSimple> {
            Ok(self.state.simple())
        }
        fn GetText(&self, max: i32) -> Result<BSTR> {
            self.state.text_calls.fetch_add(1, Ordering::SeqCst);
            if max < -1 {
                return Err(E_INVALIDARG.into());
            }
            let (start, end) = *self.endpoints.lock().unwrap();
            let end = if max == -1 {
                end
            } else {
                end.min(start + max as usize)
            };
            Ok(TEXT[start..end].into())
        }
        fn Move(&self, unit: TextUnit, count: i32) -> Result<i32> {
            // The fixture is one line/document; there is no adjacent enclosing unit.
            if unit != TextUnit_Character {
                return Ok(0);
            }
            let (start, end) = *self.endpoints.lock().unwrap();
            let offset = count.clamp(-(start as i32), (TEXT.len() - end) as i32);
            *self.endpoints.lock().unwrap() = (
                (start as i32 + offset) as usize,
                (end as i32 + offset) as usize,
            );
            Ok(offset)
        }
        fn MoveEndpointByUnit(
            &self,
            endpoint: TextPatternRangeEndpoint,
            unit: TextUnit,
            count: i32,
        ) -> Result<i32> {
            let old = self.position(endpoint);
            let next = if unit == TextUnit_Character {
                (old as i64 + i64::from(count)).clamp(0, TEXT.len() as i64) as usize
            } else if count < 0 {
                0
            } else if count > 0 {
                TEXT.len()
            } else {
                old
            };
            self.set_position(endpoint, next);
            Ok(if unit == TextUnit_Character {
                next as i32 - old as i32
            } else {
                (next as i32 - old as i32).signum()
            })
        }
        fn MoveEndpointByRange(
            &self,
            endpoint: TextPatternRangeEndpoint,
            other: Ref<ITextRangeProvider>,
            other_endpoint: TextPatternRangeEndpoint,
        ) -> Result<()> {
            let position = self.target_position(other, other_endpoint)?;
            self.set_position(endpoint, position);
            Ok(())
        }
        fn Select(&self) -> Result<()> {
            *self.state.selection.lock().unwrap() = *self.endpoints.lock().unwrap();
            Ok(())
        }
        fn AddToSelection(&self) -> Result<()> {
            self.Select()
        }
        fn RemoveFromSelection(&self) -> Result<()> {
            let start = self.position(TextPatternRangeEndpoint_Start);
            *self.state.selection.lock().unwrap() = (start, start);
            Ok(())
        }
        fn ScrollIntoView(&self, _top: BOOL) -> Result<()> {
            Ok(())
        }
        fn GetChildren(&self) -> Result<*mut SAFEARRAY> {
            let array = unsafe { SafeArrayCreateVector(VT_UNKNOWN, 0, 0) };
            if array.is_null() {
                Err(E_OUTOFMEMORY.into())
            } else {
                Ok(array)
            }
        }
    }

    struct WindowProvider {
        provider: IRawElementProviderSimple,
    }
    unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if msg == WM_GETOBJECT && lp.0 == UiaRootObjectId as isize {
            let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WindowProvider;
            if let Some(state) = unsafe { state.as_ref() } {
                return unsafe { UiaReturnRawElementProvider(hwnd, wp, lp, &state.provider) };
            }
        }
        if msg == WM_DESTROY {
            unsafe {
                UiaReturnRawElementProvider(hwnd, WPARAM(0), LPARAM(0), None);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostQuitMessage(0);
            }
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    struct Fixture {
        state: Arc<State>,
        thread: Option<thread::JoinHandle<()>>,
    }
    impl Fixture {
        fn start(mode: Mode, compatibility: bool, document: bool) -> Result<Self> {
            let state = Arc::new(State {
                hwnd: AtomicIsize::new(0),
                mode,
                document,
                id: format!(
                    "password-fixture-{}-{compatibility}-{document}",
                    mode.name()
                ),
                text_calls: AtomicUsize::new(0),
                value_calls: AtomicUsize::new(0),
                password_calls: AtomicUsize::new(0),
                selection: Mutex::new((BEFORE.len(), BEFORE.len())),
            });
            let ui_state = state.clone();
            let (tx, rx) = mpsc::channel();
            let thread = thread::spawn(move || {
                let setup = (|| -> Result<_> {
                    unsafe {
                        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
                    }
                    let hwnd = unsafe {
                        CreateWindowExW(
                            WINDOW_EX_STYLE::default(),
                            w!("WritePilotPasswordFixture"),
                            w!("WritePilot synthetic password-property test"),
                            WS_OVERLAPPEDWINDOW,
                            140,
                            140,
                            620,
                            220,
                            None,
                            None,
                            None,
                            None,
                        )?
                    };
                    ui_state.hwnd.store(hwnd.0 as isize, Ordering::SeqCst);
                    let provider = Box::new(WindowProvider {
                        provider: ui_state.simple(),
                    });
                    unsafe {
                        SetWindowLongPtrW(
                            hwnd,
                            GWLP_USERDATA,
                            (&*provider as *const WindowProvider) as isize,
                        );
                        let _ = ShowWindow(hwnd, SW_SHOW);
                        let _ = SetForegroundWindow(hwnd);
                        let _ = SetFocus(Some(hwnd));
                    }
                    Ok(provider)
                })();
                match setup {
                    Ok(provider) => {
                        let _ = tx.send(Ok(()));
                        let mut msg = MSG::default();
                        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
                            unsafe {
                                let _ = TranslateMessage(&msg);
                                DispatchMessageW(&msg);
                            }
                        }
                        drop(provider);
                    }
                    Err(error) => {
                        let _ = tx.send(Err(error.code().0));
                    }
                }
                unsafe {
                    CoUninitialize();
                }
            });
            rx.recv_timeout(Duration::from_secs(5))
                .map_err(|_| Error::from_hresult(E_FAIL))?
                .map_err(|code| Error::from_hresult(HRESULT(code)))?;
            Ok(Self {
                state,
                thread: Some(thread),
            })
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            unsafe {
                let _ = PostMessageW(Some(self.state.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    struct Property {
        json: String,
        boolean: Option<bool>,
    }
    fn describe(value: Result<VARIANT>) -> Property {
        match value {
            Ok(value) => {
                let boolean = (value.vt() == VT_BOOL)
                    .then(|| unsafe { value.Anonymous.Anonymous.Anonymous.boolVal.0 != 0 });
                let reserved = IUnknown::try_from(&value)
                    .ok()
                    .zip(unsafe { UiaGetReservedNotSupportedValue().ok() })
                    .is_some_and(|(value, reserved)| value == reserved);
                Property {
                    json: format!(
                        "{{\"vt\":{},\"boolean\":{},\"not_supported\":{reserved}}}",
                        value.vt().0,
                        boolean.map_or("null", |b| if b { "true" } else { "false" })
                    ),
                    boolean,
                }
            }
            Err(error) => Property {
                json: format!("{{\"error_hresult\":\"{:08X}\"}}", error.code().0 as u32),
                boolean: None,
            },
        }
    }

    fn case(mode: Mode, compatibility: bool, document: bool) -> Result<(String, bool)> {
        let fixture = Fixture::start(mode, compatibility, document)?;
        let state = &fixture.state;
        let automation: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)? };
        let timeouts: IUIAutomation2 = automation.cast()?;
        unsafe {
            timeouts.SetConnectionTimeout(2000)?;
            timeouts.SetTransactionTimeout(2000)?;
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let element = loop {
            if let Ok(element) = unsafe { automation.GetFocusedElement() }
                && unsafe { element.CurrentAutomationId() }
                    .is_ok_and(|id| id.to_string() == state.id)
                && unsafe { GetForegroundWindow() } == state.hwnd()
            {
                break element;
            }
            if Instant::now() >= deadline {
                return Err(HRESULT(UIA_E_TIMEOUT as i32).into());
            }
            thread::sleep(Duration::from_millis(10));
        };
        let raw = describe(unsafe { state.simple().GetPropertyValue(UIA_IsPasswordPropertyId) });
        let plain = describe(unsafe { element.GetCurrentPropertyValue(UIA_IsPasswordPropertyId) });
        let explicit =
            describe(unsafe { element.GetCurrentPropertyValueEx(UIA_IsPasswordPropertyId, true) });
        let raw_text_calls = state.text_calls.load(Ordering::SeqCst);
        let raw_value_calls = state.value_calls.load(Ordering::SeqCst);
        let password_calls_before = state.password_calls.load(Ordering::SeqCst);
        // VT_EMPTY delegates to the HWND provider. If that provider explicitly supplies
        // false, Ex(true) reports false too and the case is a readable host-fallback control.
        let should_read = matches!(mode, Mode::False)
            || (matches!(mode, Mode::Empty) && explicit.boolean == Some(false));
        let property_valid = match mode {
            Mode::False => explicit.boolean == Some(false),
            Mode::True => explicit.boolean == Some(true),
            Mode::Empty => true,
            Mode::NotSupported | Mode::Failure => explicit.boolean.is_none(),
        };
        let app = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|v| v.to_string_lossy().into_owned()))
            .ok_or_else(|| Error::from_hresult(E_FAIL))?;
        let (reader, readings) = writepilot_field::FieldReader::start();
        reader.set_compatibility(if compatibility {
            vec![app.clone()]
        } else {
            Vec::new()
        });
        reader.read_now();
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut matched = None;
        while Instant::now() < deadline {
            match readings.recv_timeout(Duration::from_millis(250)) {
                Ok(reading)
                    if reading.target.focus == state.hwnd().0 as isize
                        && reading.target.foreground == state.hwnd().0 as isize
                        && reading.target.pid == std::process::id()
                        && reading.field.automation_id == state.id =>
                {
                    matched = Some(reading);
                    break;
                }
                Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => reader.read_now(),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        drop(reader);
        // A closed output channel proves the actual reader stopped before counters are sampled
        // and the fixture is destroyed. This avoids a prior case contaminating the next one.
        let stop_deadline = Instant::now() + Duration::from_secs(5);
        let stopped = loop {
            if Instant::now() >= stop_deadline {
                break false;
            }
            if matches!(
                readings.recv_timeout(Duration::from_millis(100)),
                Err(mpsc::RecvTimeoutError::Disconnected)
            ) {
                break true;
            }
        };
        let calls = state.text_calls.load(Ordering::SeqCst);
        let value_calls = state.value_calls.load(Ordering::SeqCst);
        let property_calls = state.password_calls.load(Ordering::SeqCst) - password_calls_before;
        let (reading_json, field_ok) = matched.map_or(("null".into(), false), |reading| {
            let field = reading.field;
            let empty = field.before.is_empty() && field.after.is_empty() && field.selected.is_empty();
            let exact = field.before == BEFORE && field.after == AFTER && field.selected.is_empty();
            let valid = if should_read { field.readable && !field.password && exact && calls > 0
                    && (!document || value_calls > 0) }
                else { !field.readable && field.password && empty && calls == 0 && value_calls == 0 };
            (format!("{{\"target_matched\":true,\"app_matched\":{},\"readable\":{},\"password\":{},\"before_len\":{},\"after_len\":{},\"selected_len\":{},\"text_empty\":{empty},\"synthetic_context_exact\":{exact}}}",
                field.app == app, field.readable, field.password, field.before.len(), field.after.len(), field.selected.len()), valid && field.app == app)
        });
        let ok = property_valid
            && raw_text_calls == 0
            && raw_value_calls == 0
            && property_calls > 0
            && stopped
            && field_ok;
        let json = format!(
            "{{\"mode\":\"{}\",\"document_value_pattern\":{document},\"compatibility\":{compatibility},\"provider_raw\":{},\"client_plain\":{},\"client_ex\":{},\"should_read\":{should_read},\"property_valid\":{property_valid},\"raw_text_calls\":{raw_text_calls},\"raw_value_calls\":{raw_value_calls},\"reader_password_calls\":{property_calls},\"text_calls\":{calls},\"value_calls\":{value_calls},\"reader_stopped\":{stopped},\"reading\":{reading_json},\"ok\":{ok}}}",
            mode.name(),
            raw.json,
            plain.json,
            explicit.json
        );
        Ok((json, ok))
    }

    pub fn run() -> Result<bool> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        }
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            lpszClassName: w!("WritePilotPasswordFixture"),
            ..Default::default()
        };
        if unsafe { RegisterClassW(&class) } == 0 {
            return Err(Error::from_thread());
        }
        let mut cases = Vec::new();
        let mut passed = 0;
        for document in [false, true] {
            for compatibility in [false, true] {
                for mode in [
                    Mode::False,
                    Mode::True,
                    Mode::Empty,
                    Mode::NotSupported,
                    Mode::Failure,
                ] {
                    let (json, ok) = match case(mode, compatibility, document) {
                        Ok(result) => result,
                        Err(error) => (
                            format!(
                                "{{\"mode\":\"{}\",\"document_value_pattern\":{document},\"compatibility\":{compatibility},\"error_hresult\":\"{:08X}\",\"ok\":false}}",
                                mode.name(),
                                error.code().0 as u32
                            ),
                            false,
                        ),
                    };
                    println!("{json}");
                    passed += usize::from(ok);
                    cases.push(json);
                }
            }
        }
        let ok = passed == 20;
        let result = format!(
            "{{\"probe\":\"password_provider\",\"checks_passed\":{passed},\"checks_total\":20,\"ok\":{ok},\"cases\":[{}]}}",
            cases.join(",")
        );
        std::fs::write("result.json", result).map_err(|_| Error::from_hresult(E_FAIL))?;
        println!("password_provider: {passed}/20");
        unsafe {
            CoUninitialize();
        }
        Ok(ok)
    }
}
