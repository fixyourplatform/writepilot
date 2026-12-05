//! Owned blank native lines for the measured Telegram Qt editor. The host keeps
//! formatting and layout; the existing overlay alone draws suggestion words.
use super::{ReservationGeometry, WordAnchor, canonical, reservation_editor as editor};
use std::time::{Duration, Instant};
use windows::{
    core::{Interface,IUnknown},
    Win32::{
        Foundation::{HWND, LPARAM, POINT, WPARAM},
        System::{
            Com::{CoCreateInstance, CLSCTX_INPROC_SERVER, SAFEARRAY},
            Ole::{SafeArrayDestroy, SafeArrayGetDim, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayGetVartype},
            Variant::{VARIANT,VARENUM,VT_BOOL,VT_I4,VT_R8,VT_DISPATCH},
        },
        UI::{
            Accessibility::{AccessibleObjectFromWindow,IAccessible,IRawElementProviderFragment,
                UiaProviderFromIAccessible,UIA_PFIA_UNWRAP_BRIDGE,ProviderOptions_ServerSideProvider,ROLE_SYSTEM_TEXT,
                CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationElement,
                IUIAutomationTextPattern, IUIAutomationTextRange, IUIAutomationValuePattern,
                UIA_MenuControlTypeId,UIA_IsWindowPatternAvailablePropertyId,UIA_WindowPatternId,
                TextPatternRangeEndpoint_End as END, TextPatternRangeEndpoint_Start as START,
                TextUnit_Character, UIA_EditControlTypeId, UIA_IsPasswordPropertyId,
                UIA_TextPatternId, UIA_ValuePatternId},
            Input::KeyboardAndMouse::{GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD,
                KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, VIRTUAL_KEY},
            WindowsAndMessaging::{GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
                GetLastActivePopup,GetClassNameW,GetAncestor,GA_ROOT,IsWindowVisible,OBJID_CLIENT,WM_CLOSE,
                GUITHREADINFO, IsWindow, SendMessageTimeoutW,
                SMTO_ABORTIFHUNG, SMTO_BLOCK, WM_KEYDOWN, WM_KEYUP},
        },
    },
};
use writepilot_field::{Rect, Target};
use writepilot_hook::InputError;
use std::sync::atomic::{AtomicU8,AtomicI32,Ordering};

static STAGE:AtomicU8=AtomicU8::new(0);
static HRESULT:AtomicI32=AtomicI32::new(i32::MIN);
static POPUP_PROPERTY_VT:AtomicI32=AtomicI32::new(-1);
static POPUP_PATTERN_HRESULT:AtomicI32=AtomicI32::new(i32::MIN);
static POPUP_PATTERN_PRESENT:AtomicU8=AtomicU8::new(2);
pub(super) fn diagnostics()->(u8,i32){(STAGE.load(Ordering::Relaxed),HRESULT.load(Ordering::Relaxed))}
pub(super) fn popup_pattern_diagnostics()->(i32,i32,u8){(POPUP_PROPERTY_VT.load(Ordering::Relaxed),POPUP_PATTERN_HRESULT.load(Ordering::Relaxed),POPUP_PATTERN_PRESENT.load(Ordering::Relaxed))}
fn stage(value:u8){STAGE.store(value,Ordering::Relaxed);}

type Result<T> = std::result::Result<T, InputError>;
fn unavailable() -> InputError { InputError::TargetChanged("native line reservation is not verified") }
fn call<T>(value: windows::core::Result<T>) -> Result<T> { value.map_err(|e|{HRESULT.store(e.code().0,Ordering::Relaxed);unavailable()}) }

fn supported_root(target:&Target)->bool {
    let mut class=[0u16;80];let n=unsafe{GetClassNameW(HWND(target.foreground as *mut _),&mut class)};
    n>0 && super::retention::supported_qt_root(&String::from_utf16_lossy(&class[..n as usize]))
}
pub(super) fn eligible(reading: &writepilot_field::Reading) -> bool {
    super::reservation_eligible(reading, supported_root)
}

struct Array(*mut SAFEARRAY);
impl Drop for Array { fn drop(&mut self) { if !self.0.is_null() { unsafe { let _ = SafeArrayDestroy(self.0); } } } }
unsafe fn array<T: Copy + Default>(raw: *mut SAFEARRAY, limit: usize, kind:VARENUM) -> Result<Vec<T>> {
    let owned = Array(raw);
    if owned.0.is_null() { return Err(unavailable()); }
    if unsafe { SafeArrayGetDim(raw) } != 1 || call(unsafe { SafeArrayGetVartype(raw) })? != kind { return Err(unavailable()); }
    let low = call(unsafe { SafeArrayGetLBound(raw, 1) })?;
    let high = call(unsafe { SafeArrayGetUBound(raw, 1) })?;
    let count = (i64::from(high) - i64::from(low) + 1).max(0) as usize;
    if count > limit { return Err(unavailable()); }
    let mut values = Vec::with_capacity(count);
    for index in low..=high {
        let mut value = T::default();
        call(unsafe { SafeArrayGetElement(raw, &index, (&mut value as *mut T).cast()) })?;
        values.push(value);
    }
    Ok(values)
}
fn id(element: &IUIAutomationElement) -> Result<Vec<i32>> {
    unsafe { array(call(element.GetRuntimeId())?, 64, VT_I4) }
}
fn bounds(element: &IUIAutomationElement) -> Result<Rect> {
    let r = call(unsafe { element.CurrentBoundingRectangle() })?;
    if r.right <= r.left || r.bottom <= r.top || r.right - r.left > 10000 || r.bottom - r.top > 10000 { return Err(unavailable()); }
    Ok(Rect { left:r.left, top:r.top, right:r.right, bottom:r.bottom })
}
fn rects(range: &IUIAutomationTextRange) -> Result<Vec<Rect>> {
    let values: Vec<f64> = unsafe { array(call(range.GetBoundingRectangles())?, 1024, VT_R8) }?;
    if values.len() % 4 != 0 { return Err(unavailable()); }
    values.chunks_exact(4).filter(|v| v[2] > 0.0 && v[3] > 0.0).map(|v| {
        if v.iter().any(|x| !x.is_finite() || x.abs() > 1_000_000.0) { return Err(unavailable()); }
        Ok(Rect { left:v[0].round() as i32, top:v[1].round() as i32,
            right:(v[0]+v[2]).round() as i32, bottom:(v[1]+v[3]).round() as i32 })
    }).collect()
}
fn packet(vk: u16, unit: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT { r#type:INPUT_KEYBOARD, Anonymous:INPUT_0 { ki:KEYBDINPUT {
            wVk:VIRTUAL_KEY(vk), wScan:unit, dwFlags:flags, time:0, dwExtraInfo:writepilot_hook::NATIVE_PREVIEW_INPUT_TAG,
    } } }
}
fn modifiers_up() -> bool {
    [0x10,0x11,0x12,0x5b,0x5c,1,2,4].iter().all(|vk| unsafe { GetAsyncKeyState(*vk) } >= 0)
}

pub(super) struct Owned {
    target: Target,
    before: String,
    lines: u8,
    automation: IUIAutomation,
    element: IUIAutomationElement,
    pattern: IUIAutomationTextPattern,
    sent: bool,
    confirmed: bool,
    logical_id:Vec<i32>,
    anchor: WordAnchor,
    retention_enabled: bool,
    suffix_override: Option<String>,
    pub geometry: Option<ReservationGeometry>,
}
impl Owned {
    pub fn prepare(target: Target, before: String, lines: u8) -> Result<Self> {
        stage(1); HRESULT.store(i32::MIN,Ordering::Relaxed);
        if !(1..=16).contains(&lines) || before.is_empty() || before.chars().count() > 16000 || !supported_root(&target) { return Err(unavailable()); }
        stage(2); let automation: IUIAutomation = call(unsafe { CoCreateInstance(&CUIAutomation8,None,CLSCTX_INPROC_SERVER) })?;
        let timeout: IUIAutomation2 = call(automation.cast())?;
        call(unsafe { timeout.SetConnectionTimeout(200) })?;
        call(unsafe { timeout.SetTransactionTimeout(200) })?;
        stage(3); let element = call(unsafe { automation.GetFocusedElement() })?;
        let class = call(unsafe { element.CurrentClassName() })?.to_string();
        stage(4); if !editor(&class) {return Err(unavailable());}
        stage(5); let pattern = call(unsafe { element.GetCurrentPatternAs(UIA_TextPatternId) })?;
        stage(6); bounds(&element)?;
        let anchor=WordAnchor::capture(&before).ok_or_else(unavailable)?;
        let mut owned = Self { target, before, lines, automation, element, pattern,
            sent:false, confirmed:false, logical_id:Vec::new(), anchor, retention_enabled:false,suffix_override:None, geometry:None };
        stage(7); owned.identity(true)?;
        stage(8); if owned.text()? != owned.before { return Err(unavailable()); }
        stage(9); owned.collapsed_at_source()?;
        // Bind the provider-local identity only while the global full UIA
        // identity, HWND/PID, focused role and rectangle prove the source.
        stage(26); owned.identity(true)?;
        owned.logical_id=owned.logical_focus()?;
        stage(27); owned.identity(true)?;
        Ok(owned)
    }
    fn identity(&self, foreground: bool) -> Result<()> {
        unsafe {
            let hwnd = HWND(self.target.focus as *mut _);
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd,Some(&mut pid));
            if !IsWindow(Some(hwnd)).as_bool() || pid != self.target.pid
                || call(self.element.CurrentProcessId())? != self.target.pid as i32
                || id(&self.element)? != self.target.element_id
                || call(self.element.CurrentControlType())? != UIA_EditControlTypeId
                || !call(self.element.CurrentIsEnabled())?.as_bool()
                || !editor(&call(self.element.CurrentClassName())?.to_string()) {
                return Err(unavailable());
            }
            let password = call(self.element.GetCurrentPropertyValueEx(UIA_IsPasswordPropertyId,true))?;
            if password.Anonymous.Anonymous.vt != VT_BOOL || password.Anonymous.Anonymous.Anonymous.boolVal.0 != 0 { return Err(unavailable()); }
            let value: IUIAutomationValuePattern = call(self.element.GetCurrentPatternAs(UIA_ValuePatternId))?;
            if call(value.CurrentIsReadOnly())?.as_bool() { return Err(unavailable()); }
            if foreground {
                if GetForegroundWindow().0 as isize != self.target.foreground { return Err(unavailable()); }
                let current = call(self.automation.GetFocusedElement())?;
                if id(&current)? != self.target.element_id { return Err(unavailable()); }
                let mut gui = GUITHREADINFO { cbSize:size_of::<GUITHREADINFO>() as u32, ..Default::default() };
                call(GetGUIThreadInfo(0,&mut gui))?;
                if gui.hwndFocus.0 as isize != self.target.focus { return Err(unavailable()); }
            }
        }
        Ok(())
    }
    fn logical_focus(&self)->Result<Vec<i32>> {
        let mut raw=std::ptr::null_mut();
        call(unsafe{AccessibleObjectFromWindow(HWND(self.target.foreground as *mut _),OBJID_CLIENT.0 as u32,&IAccessible::IID,&mut raw)})?;
        let root:IAccessible=unsafe{Interface::from_raw(raw)};
        let focused=call(unsafe{root.accFocus()})?;
        let (accessible,child)=unsafe{match focused.Anonymous.Anonymous.vt {
            VT_I4=>(root,focused.Anonymous.Anonymous.Anonymous.lVal),
            VT_DISPATCH=>{
                let dispatch=focused.Anonymous.Anonymous.Anonymous.pdispVal.as_ref().ok_or_else(unavailable)?;
                (call(dispatch.cast::<IAccessible>())?,0)
            },
            _=>return Err(unavailable()),
        }};
        if child<0 {return Err(unavailable());}
        let child_value=VARIANT::from(child);
        let role=call(unsafe{accessible.get_accRole(&child_value)})?;
        if unsafe{role.Anonymous.Anonymous.vt}!=VT_I4 || unsafe{role.Anonymous.Anonymous.Anonymous.lVal}!=ROLE_SYSTEM_TEXT as i32 {return Err(unavailable());}
        let (mut left,mut top,mut width,mut height)=(0i32,0i32,0i32,0i32);
        call(unsafe{accessible.accLocation(&mut left,&mut top,&mut width,&mut height,&child_value)})?;
        let rectangle=Rect{left,top,right:left.checked_add(width).ok_or_else(unavailable)?,bottom:top.checked_add(height).ok_or_else(unavailable)?};
        if width<=0 || height<=0 || rectangle!=bounds(&self.element)? {return Err(unavailable());}
        let provider=call(unsafe{UiaProviderFromIAccessible(&accessible,child,UIA_PFIA_UNWRAP_BRIDGE)})?;
        if call(unsafe{provider.ProviderOptions()})?.0 & ProviderOptions_ServerSideProvider.0==0 {return Err(unavailable());}
        let fragment:IRawElementProviderFragment=call(provider.cast())?;
        // This is an opaque provider-local identity, bound to the exact full UIA
        // source above. Do not reconstruct a client RuntimeId from its contents.
        let value:Vec<i32>=unsafe{array(call(fragment.GetRuntimeId())?,64,VT_I4)}?;
        if value.is_empty(){return Err(unavailable());}
        Ok(value)
    }
    fn routing(&self,source_focus:bool)->Result<()> {
        let root=HWND(self.target.foreground as *mut _);
        let mut pid=0;
        let thread=unsafe{GetWindowThreadProcessId(root,Some(&mut pid))};
        if thread==0 || pid!=self.target.pid || !unsafe{IsWindow(Some(root))}.as_bool(){return Err(unavailable());}
        let mut gui=GUITHREADINFO{cbSize:size_of::<GUITHREADINFO>() as u32,..Default::default()};
        call(unsafe{GetGUIThreadInfo(thread,&mut gui)})?;
        // Mouse/menu/move grabs and a visible native popup are observable vetoes.
        // Qt's arbitrary in-process keyboard grabber has no Win32 query API.
        if gui.flags.0 & !1 != 0 || !gui.hwndCapture.0.is_null() || !gui.hwndMenuOwner.0.is_null() || !gui.hwndMoveSize.0.is_null()
            || (!gui.hwndActive.0.is_null() && gui.hwndActive!=root) {return Err(unavailable());}
        let popup=unsafe{GetLastActivePopup(root)};
        if popup!=root && !popup.0.is_null() && unsafe{IsWindowVisible(popup)}.as_bool(){return Err(unavailable());}
        if source_focus && self.logical_focus()?!=self.logical_id {return Err(unavailable());}
        Ok(())
    }
    fn clear_routing(&self)->Result<()> {self.routing(true)}
    /// A foreign focused control is not a source Text witness. Bind it through
    /// its full UIA identity and a bounded ancestor chain to the retained root.
    fn foreign_focus(&self)->Result<super::retention::ForeignFocusWitness> {
        let focus=call(unsafe{self.automation.GetFocusedElement()})?;
        let focus_id=id(&focus)?;
        let focus_pid=call(unsafe{focus.CurrentProcessId()})?;
        let focused=call(unsafe{focus.CurrentHasKeyboardFocus()})?.as_bool();
        if focus_pid!=self.target.pid as i32 || focus_id.is_empty() || focus_id==self.target.element_id || !focused {return Err(unavailable());}
        let walker=call(unsafe{self.automation.ControlViewWalker()})?;
        let mut ancestor=focus;let mut seen=Vec::with_capacity(17);
        for depth in 0..=16 {
            if call(unsafe{ancestor.CurrentProcessId()})?!=self.target.pid as i32{return Err(unavailable());}
            let ancestor_id=id(&ancestor)?;
            if ancestor_id.is_empty() || seen.contains(&ancestor_id){return Err(unavailable());}
            seen.push(ancestor_id.clone());
            let native=call(unsafe{ancestor.CurrentNativeWindowHandle()})?;
            if native.0 as isize==self.target.foreground {
                let mut pid=0;
                if !unsafe{IsWindow(Some(native))}.as_bool() || unsafe{GetWindowThreadProcessId(native,Some(&mut pid))}==0
                    || pid!=self.target.pid || unsafe{GetAncestor(native,GA_ROOT)}!=native{return Err(unavailable());}
                let witness=super::retention::ForeignFocusWitness{id:focus_id,pid:focus_pid as u32,focused,
                    root_id:ancestor_id,root:native.0 as isize,root_pid:pid};
                return if super::retention::foreign_focus_allowed(&self.target.element_id,self.target.pid,self.target.foreground,&witness){Ok(witness)}else{Err(unavailable())};
            }
            if depth==16{break;}
            ancestor=call(unsafe{walker.GetParentElement(&ancestor)})?;
        }
        Err(unavailable())
    }
    /// One specific queued recovery click; never a reusable rectangle permission.
    pub fn focus_moved(&self)->bool {
        self.identity(false).is_ok() && self.ranges().is_ok()
            && self.foreign_focus().is_ok()
    }
    pub fn recovery_at(&self,x:i32,y:i32)->Result<()> {
        self.identity(false)?;self.routing(false)?;
        if unsafe{GetForegroundWindow()}.0 as isize!=self.target.foreground{return Err(unavailable());}
        let foreign=self.foreign_focus()?;
        let (prefix,_)=self.ranges()?;
        let field=bounds(&self.element)?;
        if x<field.left || x>=field.right || y<field.top || y>=field.bottom{return Err(unavailable());}
        let row=self.last_prefix_character(&prefix)?;
        if !row.iter().any(|r|y>=r.top && y<r.bottom){return Err(unavailable());}
        let point=POINT{x,y};
        let mut hit=call(unsafe{self.automation.ElementFromPoint(point)})?;
        let walker=call(unsafe{self.automation.ControlViewWalker()})?;
        let mut matched=false;
        for depth in 0..=3 {
            if id(&hit)?==self.target.element_id{matched=true;break;}
            if depth==3{break;}
            hit=call(unsafe{walker.GetParentElement(&hit)})?;
        }
        if !matched{return Err(unavailable());}
        self.identity(false)?;self.routing(false)?;self.ranges()?;
        let current=self.foreign_focus()?;
        if !super::retention::foreign_focus_unchanged(&self.target.element_id,self.target.pid,self.target.foreground,&foreign,&current){return Err(unavailable());}
        Ok(())
    }
    fn popup_routing(&self,popup:HWND)->Result<()> {
        stage(41);self.identity(false)?;stage(42);self.ranges()?;
        stage(43);
        if popup.0.is_null() || popup.0 as isize==self.target.foreground || popup.0 as isize==self.target.focus
            || !unsafe{IsWindow(Some(popup))}.as_bool() || !unsafe{IsWindowVisible(popup)}.as_bool(){return Err(unavailable());}
        let (mut source_pid,mut popup_pid)=(0,0);
        stage(44);
        let source_thread=unsafe{GetWindowThreadProcessId(HWND(self.target.foreground as *mut _),Some(&mut source_pid))};
        let popup_thread=unsafe{GetWindowThreadProcessId(popup,Some(&mut popup_pid))};
        if source_pid!=self.target.pid || popup_pid!=self.target.pid || source_thread==0 || popup_thread!=source_thread{return Err(unavailable());}
        let mut gui=GUITHREADINFO{cbSize:size_of::<GUITHREADINFO>() as u32,..Default::default()};
        stage(45);
        call(unsafe{GetGUIThreadInfo(source_thread,&mut gui)})?;
        // Actual Qt6112 popup has GW_OWNER=0. Its positive association is the
        // exact source GUI thread plus foreground/active/focus/capture all Menu.
        if unsafe{GetForegroundWindow()}!=popup || gui.hwndActive!=popup || gui.hwndFocus!=popup || gui.hwndCapture!=popup
            || gui.flags.0 & !1 !=0 || !gui.hwndMenuOwner.0.is_null() || !gui.hwndMoveSize.0.is_null(){return Err(unavailable());}
        let mut class=[0u16;80];let count=unsafe{GetClassNameW(popup,&mut class)};
        stage(46);
        if count<=0 || String::from_utf16_lossy(&class[..count as usize])!="Qt6112QWindowPopupSaveBits"{return Err(unavailable());}
        Ok(())
    }
    /// One consumed physical Esc/Alt+F4 pair can cancel the exact active menu.
    /// There is no keyboard fallback, repeated Close, or source-window Close.
    pub fn dismiss_popup(&self,window:isize,pid:u32)->Result<()> {
        stage(40);HRESULT.store(i32::MIN,Ordering::Relaxed);
        POPUP_PROPERTY_VT.store(-1,Ordering::Relaxed);POPUP_PATTERN_HRESULT.store(i32::MIN,Ordering::Relaxed);POPUP_PATTERN_PRESENT.store(2,Ordering::Relaxed);
        if pid!=self.target.pid{return Err(unavailable());}
        let popup=HWND(window as *mut _);self.popup_routing(popup)?;
        stage(48);
        let element=call(unsafe{self.automation.ElementFromHandle(popup)})?;
        stage(49);
        let runtime=id(&element)?;
        let validate=||->Result<()> {
            self.popup_routing(popup)?;
            stage(50);
            if call(unsafe{element.CurrentNativeWindowHandle()})?!=popup
                || call(unsafe{element.CurrentProcessId()})?!=self.target.pid as i32
                || call(unsafe{element.CurrentControlType()})?!=UIA_MenuControlTypeId
                || call(unsafe{element.CurrentClassName()})?.to_string()!="class Ui::PopupMenu" || id(&element)?!=runtime{return Err(unavailable());}
            Ok(())
        };
        validate()?;
        stage(51);
        // Availability with ignoreDefault=true may be UIA's reserved NotSupported
        // value. Preserve it only as bounded diagnostics, never as false/absence.
        let available=call(unsafe{element.GetCurrentPropertyValueEx(UIA_IsWindowPatternAvailablePropertyId,true)})?;
        POPUP_PROPERTY_VT.store(unsafe{available.Anonymous.Anonymous.vt}.0 as i32,Ordering::Relaxed);
        let mut raw=std::ptr::null_mut();
        // SAFETY: generated typed COM entry point; the convenience wrapper turns
        // S_OK+null into an error and would lose the provider's absence result.
        let hresult=unsafe{(element.vtable().GetCurrentPattern)(element.as_raw(),UIA_WindowPatternId,&mut raw)};
        let present=!raw.is_null();
        // A non-null out parameter transfers one reference, even when an
        // unexpected HRESULT is returned. Its guard releases that reference.
        let _pattern=present.then(||unsafe{IUnknown::from_raw(raw)});
        POPUP_PATTERN_HRESULT.store(hresult.0,Ordering::Relaxed);POPUP_PATTERN_PRESENT.store(u8::from(present),Ordering::Relaxed);
        if !super::retention::window_pattern_absent(hresult.0,present){
            HRESULT.store(hresult.0,Ordering::Relaxed);return Err(unavailable());
        }
        validate()?;
        stage(52);
        let mut result=0;
        // The explicit successful-null WindowPattern and measured Ui::PopupMenu
        // class authorize one addressed WM_CLOSE; never fall back after a call.
        let _=unsafe{SendMessageTimeoutW(popup,WM_CLOSE,WPARAM(0),LPARAM(0),SMTO_ABORTIFHUNG|SMTO_BLOCK,200,Some(&mut result))};
        let started=Instant::now();
        stage(53);
        loop {
            if !unsafe{IsWindow(Some(popup))}.as_bool() || !unsafe{IsWindowVisible(popup)}.as_bool(){
                stage(54);self.identity(false)?;stage(55);self.ranges()?;stage(56);return Ok(());
            }
            if started.elapsed()>=Duration::from_millis(400){return Err(unavailable());}
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    fn document(&self) -> Result<IUIAutomationTextRange> { call(unsafe { self.pattern.DocumentRange() }) }
    fn text_of(&self, range: &IUIAutomationTextRange) -> Result<String> {
        let limit=super::retention::MAX_SOURCE_CHARS*2+16*2+1;
        let text=canonical(&call(unsafe { range.GetText(limit as i32) })?.to_string());
        if text.encode_utf16().count()>=limit {return Err(unavailable());}
        Ok(text)
    }
    fn text(&self) -> Result<String> { self.text_of(&self.document()?) }
    fn suffix(&self)->String {self.suffix_override.clone().unwrap_or_else(||"\n\u{a0}".repeat(self.lines as usize))}
    fn collapsed_at_source(&self) -> Result<()> {
        let selection = call(unsafe { self.pattern.GetSelection() })?;
        if call(unsafe { selection.Length() })? != 1 { return Err(unavailable()); }
        let caret = call(unsafe { selection.GetElement(0) })?;
        if call(unsafe { caret.CompareEndpoints(START,&caret,END) })? != 0 { return Err(unavailable()); }
        let prefix = self.document()?;
        call(unsafe { prefix.MoveEndpointByRange(END,&caret,START) })?;
        if self.text_of(&prefix)? != self.before { return Err(unavailable()); }
        Ok(())
    }
    fn ranges(&self) -> Result<(IUIAutomationTextRange,IUIAutomationTextRange)> {
        if self.text()? != format!("{}{}",self.before,self.suffix()) { return Err(unavailable()); }
        let suffix = self.document()?;
        call(unsafe { suffix.MoveEndpointByRange(START,&suffix,END) })?;
        let units=self.suffix().encode_utf16().count() as i32;
        let moved = call(unsafe { suffix.MoveEndpointByUnit(START,TextUnit_Character,-units) })?;
        if moved != -units || self.text_of(&suffix)? != self.suffix() { return Err(unavailable()); }
        let prefix = self.document()?;
        call(unsafe { prefix.MoveEndpointByRange(END,&suffix,START) })?;
        if self.text_of(&prefix)? != self.before { return Err(unavailable()); }
        Ok((prefix,suffix))
    }
    fn character_before(&self, end:&IUIAutomationTextRange, distance:i32)->Result<IUIAutomationTextRange> {
        let character=call(unsafe{end.Clone()})?;
        call(unsafe{character.MoveEndpointByRange(START,&character,END)})?;
        if call(unsafe{character.MoveEndpointByUnit(START,TextUnit_Character,-distance)})? != -distance {return Err(unavailable());}
        call(unsafe{character.MoveEndpointByRange(END,&character,START)})?;
        if call(unsafe{character.MoveEndpointByUnit(END,TextUnit_Character,1)})? != 1 {return Err(unavailable());}
        Ok(character)
    }
    fn last_prefix_character(&self, prefix:&IUIAutomationTextRange)->Result<Vec<Rect>> {
        for distance in 1..=64 {
            let Ok(character)=self.character_before(prefix,distance) else{break;};
            let r=rects(&character)?;
            if !r.is_empty(){return Ok(r);}
        }
        Err(unavailable())
    }
    pub fn insert(&mut self) -> Result<()> {
        stage(10);
        self.identity(true)?;
        self.collapsed_at_source()?;
        if self.text()? != self.before || !modifiers_up() { return Err(unavailable()); }
        let mut input = Vec::new();
        for _ in 0..self.lines { for unit in [0x2028,0xa0] {
            input.push(packet(0,unit,KEYEVENTF_UNICODE)); input.push(packet(0,unit,KEYEVENTF_UNICODE|KEYEVENTF_KEYUP));
        } }
        stage(11);
        let count = unsafe { SendInput(&input,size_of::<INPUT>() as i32) };
        self.sent = count > 0;
        self.suffix_override=Some(super::retention::admitted_suffix("",&"\n\u{a0}".repeat(self.lines as usize),count as usize));
        if count != input.len() as u32 {
            return Err(unavailable());
        }
        let started = Instant::now();
        stage(12);
        let (_prefix,suffix) = loop {
            if let Ok(ranges) = self.ranges() { break ranges; }
            if started.elapsed() >= Duration::from_millis(400) { return Err(unavailable()); }
            std::thread::sleep(Duration::from_millis(5));
        };
        self.confirmed = true;
        stage(14);
        let caret = call(unsafe { suffix.Clone() })?;
        call(unsafe { caret.MoveEndpointByRange(END,&caret,START) })?;
        call(unsafe { caret.Select() })?;
        stage(15); self.identity(true)?;
        stage(16); self.collapsed_at_source()?;
        self.measure()
    }
    fn measure(&mut self)->Result<()> {
        let (prefix,_)=self.ranges()?;
        let field = bounds(&self.element)?;
        stage(17); let prefix_lines=self.last_prefix_character(&prefix)?;
        stage(18); let marker=rects(&self.character_before(&self.document()?,1)?)?;
        let previous=if self.lines>=2 {rects(&self.character_before(&self.document()?,3)?)?}
            // A trailing space can have its own rectangle. Use that exact
            // character; a backscan could cross a soft-wrap boundary.
            else {rects(&self.character_before(&prefix,1)?)?};
        let native_line_step=marker.last().zip(previous.last()).and_then(|(a,b)|{
            let step=a.top-b.top; (step>0).then_some(step)
        });
        self.geometry = Some(ReservationGeometry { field, prefix_lines,
            native_line_step,
            additional_lines:self.lines });
        stage(19); Ok(())
    }
    pub fn source(&self)->&str {&self.before}
    pub fn host_gone(&self)->bool {
        let hwnd=HWND(self.target.focus as *mut _);let mut pid=0;
        unsafe{GetWindowThreadProcessId(hwnd,Some(&mut pid));}
        !unsafe{IsWindow(Some(hwnd))}.as_bool() || pid!=self.target.pid
    }
    pub fn same_source(&self,target:&Target,before:&str)->bool {self.target==*target && self.before==before}
    fn current_prefix(&self)->Result<String> {
        let text=self.text()?;
        let suffix=self.suffix();
        let prefix=text.strip_suffix(&suffix).ok_or_else(unavailable)?;
        if !self.anchor.accepts_end_edit(&self.before,prefix){return Err(unavailable());}
        Ok(prefix.into())
    }
    /// Exactly one changing physical keydown is allowed between fresh snapshots.
    /// Neither the expected source nor the new text is reconstructed from keys.
    pub fn refresh(&mut self,changed:bool)->Result<bool> {
        self.identity(true)?;self.clear_routing()?;
        let started=Instant::now();
        let original=self.before.clone();
        loop {
            let prefix=self.current_prefix()?;
            if !changed && prefix!=original {return Err(unavailable());}
            if !changed || prefix!=original {
                self.before=prefix;
                if self.collapsed_at_source().is_ok(){break;}
                self.before=original.clone();
            }
            if started.elapsed()>=Duration::from_millis(400){return Err(unavailable());}
            std::thread::sleep(Duration::from_millis(2));
        }
        self.retention_enabled=true;
        if !self.anchor.present(&self.before) {self.remove()?;return Ok(false);}
        self.measure()?;Ok(true)
    }
    /// Growing a stream appends to the existing tail; it never removes the
    /// previous reservation and therefore never shrinks the native composer.
    pub fn grow(&mut self,lines:u8)->Result<()> {
        if !self.refresh(false)? {return Err(unavailable());}
        if lines<=self.lines {return Ok(());}
        if lines>16 || !modifiers_up(){return Err(unavailable());}
        let end=self.document()?;
        call(unsafe{end.MoveEndpointByRange(START,&end,END)})?;
        call(unsafe{end.Select()})?;
        let previous=self.lines;let old_suffix=self.suffix();
        let mut input=Vec::new();
        for _ in previous..lines {for unit in [0x2028,0xa0] {
            input.push(packet(0,unit,KEYEVENTF_UNICODE));input.push(packet(0,unit,KEYEVENTF_UNICODE|KEYEVENTF_KEYUP));
        }}
        let count=unsafe{SendInput(&input,size_of::<INPUT>() as i32)};
        self.suffix_override=Some(super::retention::admitted_suffix(&old_suffix,&"\n\u{a0}".repeat((lines-previous) as usize),count as usize));
        if count!=input.len() as u32{return Err(unavailable());}
        self.lines=lines;
        let started=Instant::now();
        let (_,suffix)=loop {
            if let Ok(ranges)=self.ranges(){break ranges;}
            if started.elapsed()>=Duration::from_millis(400){return Err(unavailable());}
            std::thread::sleep(Duration::from_millis(2));
        };
        call(unsafe{suffix.MoveEndpointByRange(END,&suffix,START)})?;
        call(unsafe{suffix.Select()})?;
        self.identity(true)?;self.collapsed_at_source()?;self.measure()
    }
    pub fn remove(&mut self) -> Result<()> {
        stage(20);
        if !self.sent { return Ok(()); }
        self.identity(false)?;
        // A parent may die immediately after a permitted keydown, before its
        // refresh reply. Adopt only an exact end edit with our unchanged tail.
        if self.confirmed && self.retention_enabled && self.text()?!=self.before {
            if let Ok(prefix)=self.current_prefix(){self.before=prefix;}
        }
        stage(21); if self.confirmed && self.text()? == self.before { return Ok(()); }
        stage(22); let (prefix,suffix) = self.ranges()?;
        let restore=(||->Result<IUIAutomationTextRange>{
            let selected=call(unsafe{self.pattern.GetSelection()})?;
            if call(unsafe{selected.Length()})?!=1{return Err(unavailable());}
            let selected=call(unsafe{selected.GetElement(0)})?;
            if call(unsafe{selected.CompareEndpoints(START,&prefix,START)})?<0
                || call(unsafe{selected.CompareEndpoints(END,&prefix,END)})?>0{return Err(unavailable());}
            call(unsafe{selected.Clone()})
        })().ok();
        // A live probe showed SetFocus activates both hosts. Retain the
        // original control/range instead; cleanup must leave foreground alone.
        let foreground = unsafe { GetForegroundWindow() };
        if foreground.0 as isize == self.target.foreground { self.identity(true)?; }
        self.identity(false)?;
        self.ranges()?;
        stage(28); self.clear_routing()?;
        stage(23); call(unsafe { suffix.Select() })?;
        let selection = call(unsafe { self.pattern.GetSelection() })?;
        if call(unsafe { selection.Length() })? != 1 { return Err(unavailable()); }
        let selected = call(unsafe { selection.GetElement(0) })?;
        if self.text_of(&selected)? != self.suffix() { return Err(unavailable()); }
        if unsafe { GetForegroundWindow() } != foreground { return Err(unavailable()); }
        stage(29); self.clear_routing()?;
        if unsafe { GetForegroundWindow() } != foreground { return Err(unavailable()); }
        stage(24); let mut result = 0;
        for (message,flags) in [(WM_KEYDOWN,0x000e0001isize),(WM_KEYUP,0xc00e0001u32 as i32 as isize)] {
            let sent = unsafe { SendMessageTimeoutW(HWND(self.target.focus as *mut _),message,WPARAM(8),LPARAM(flags),
                SMTO_ABORTIFHUNG|SMTO_BLOCK,200,Some(&mut result)) };
            if sent.0 == 0 { return Err(unavailable()); }
        }
        stage(25); let started = Instant::now();
        loop {
            if self.text()? == self.before {
                if self.identity(false).is_ok() && self.clear_routing().is_ok(){
                    if let Some(restore)=restore.as_ref(){let _=unsafe{restore.Select()};}
                }
                return Ok(());
            }
            if started.elapsed() >= Duration::from_millis(400) { return Err(unavailable()); }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
