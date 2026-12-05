//! Native reservation boundary check in an explicitly prepared synthetic composer.
//! Root alone starts it in the interactive desktop; no model or clipboard access.
#![cfg_attr(windows, windows_subsystem = "windows")]
#[cfg(not(windows))]
fn main() { std::process::exit(2); }

#[cfg(windows)]
static PHASE:std::sync::atomic::AtomicU8=std::sync::atomic::AtomicU8::new(0);
#[cfg(windows)]
static GUARD:std::sync::atomic::AtomicU32=std::sync::atomic::AtomicU32::new(0);
#[cfg(windows)]
static LENGTHS:std::sync::atomic::AtomicU64=std::sync::atomic::AtomicU64::new(0);
#[cfg(windows)]
fn phase(value:u8){PHASE.store(value,std::sync::atomic::Ordering::Relaxed);}
#[cfg(windows)]
fn main() {
    unsafe {
        use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext,DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
        let _=SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    if let Some(code)=writepilot_replace::preview::helper_from_args() { std::process::exit(code); }
    if run().is_err() {
        use std::sync::atomic::Ordering::Relaxed;
        let d=writepilot_replace::preview::diagnostics();
        let lengths=LENGTHS.load(Relaxed);
        let out=format!(r#"{{"passed":false,"phase":{},"guard_bits":{},"before_chars":{},"after_chars":{},"runtime_id_items":{},"eligibility":"{}","show_gate":"{}","helper_ready":{},"spawn_error":{},"spawn_phase":"{}","own_job":{},"own_job_flags":{},"own_job_hresult":{},"show_calls":{},"rpc_show_calls":{},"parent_phase":"{}","show_result":{},"native_phase":"{}","hresult":{},"source_refusal":{}}}"#,
            PHASE.load(Relaxed),GUARD.load(Relaxed),lengths&0xffff,(lengths>>16)&0xffff,lengths>>32,
            d.eligibility,d.show_gate,d.helper_ready,d.spawn_error,d.spawn_phase,d.own_job,d.own_job_flags,d.own_job_hresult,
            d.show_calls,d.rpc_show_calls,d.parent_phase,d.show_result,d.phase,d.hresult,d.source_refusal);
        let _=std::fs::write("result.json",out); std::process::exit(1);
    }
}

#[cfg(windows)]
fn run()->Result<(),()> {
    use std::{sync::{Arc,atomic::{AtomicU8,Ordering}},time::{Duration,Instant}};
    use writepilot_replace::preview;
    phase(1);
    let args:Vec<_>=std::env::args().skip(1).collect();
    phase(2);
    let (mut pid,mut hwnd,mut app,mut mode,mut element_id)=(None,None,None,None,None);
    let mut desktop_test=false;
    for pair in args.chunks(2) { let [key,value]=pair else{return Err(())}; match key.as_str() {
        "--pid"=>pid=Some(value.parse::<u32>().map_err(|_|())?),
        "--hwnd"=>hwnd=Some(value.parse::<isize>().map_err(|_|())?),
        "--app"=>app=Some(value.clone()),
        "--mode" if ["clear","clear-space","eof","typing","expiry","refused-source","logical-focus","away","eof-away","retain","retain-eof","retain-away","retain-recover","retain-popup","retain-popup-altf4","retain-retire"].contains(&value.as_str())=>mode=Some(value.clone()),
        "--element-id"=>element_id=Some(value.split(',').map(str::parse::<i32>).collect::<Result<Vec<_>,_>>().map_err(|_|())?),
        "--desktop-test" if value=="1"=>desktop_test=true,
        _=>return Err(()),
    } }
    if !desktop_test && std::env::var("WRITEPILOT_DESKTOP_RESERVATION").as_deref()!=Ok("1") { return Err(()); }
    let (pid,hwnd,app,mode)=(pid.ok_or(())?,hwnd.ok_or(())?,app.ok_or(())?,mode.ok_or(())?);
    if !["Telegram.exe","Claude.exe","ChatGPT.exe"].iter().any(|a|app.eq_ignore_ascii_case(a)) {return Err(());}
    if mode=="logical-focus" { return logical_focus(pid,hwnd,&app,&element_id.ok_or(())?); }
    if element_id.is_some() {return Err(());}
    let source=if mode=="clear-space" {"Many letters "} else {"Many letters"};
    let (reader,readings)=writepilot_field::FieldReader::start();
    phase(3);
    reader.read_now();
    let reading=readings.recv_timeout(Duration::from_secs(5)).map_err(|_|())?;
    phase(4);
    let conditions=[reading.target.pid==pid,reading.target.foreground==hwnd,reading.field.app.eq_ignore_ascii_case(&app),
        reading.field.before==source,reading.field.after.is_empty(),preview::reservation_supported(&reading),
        reading.field.readable,reading.field.password,reading.field.read_only,reading.field.composing,reading.field.has_selection,
        reading.field.class_name.contains("Ui::InputField::Inner")];
    GUARD.store(conditions.into_iter().enumerate().fold(0,|bits,(i,yes)|bits|(u32::from(yes)<<i)),Ordering::Relaxed);
    LENGTHS.store(reading.field.before.chars().count() as u64|((reading.field.after.chars().count() as u64)<<16)|((reading.target.element_id.len() as u64)<<32),Ordering::Relaxed);
    if reading.target.pid!=pid || reading.target.foreground!=hwnd || !reading.field.app.eq_ignore_ascii_case(&app)
        || reading.field.before!=source || !reading.field.after.is_empty()
        || !preview::reservation_supported(&reading) { return Err(()); }
    let controller=preview::Controller::start();
    phase(5);
    let (hook,events)=writepilot_hook::Hook::start();
    let hook=Arc::new(hook);
    if !hook.set_input_barrier(Arc::new(controller.clone())) || !controller.bind_hook(&hook) { return Err(()); }
    preview::observe_hook_ready(true);
    phase(6);
    let ready=Arc::new(AtomicU8::new(0));
    let ack=ready.clone();
    let started=Instant::now();
    let mut queued=false;
    let mut submitted=reading.clone();
    if mode=="refused-source" {submitted.field.before.push_str(" stale");}
    phase(7);
    for _ in 0..100 {
        let ack=ack.clone();
        if controller.reserve(&submitted,1,Arc::new(||true),Arc::new(move|ok|{ack.store(if ok{1}else{2},Ordering::Release);})) {queued=true;break;}
        std::thread::sleep(Duration::from_millis(10));
    }
    if !queued { return Err(()); }
    phase(8);
    while ready.load(Ordering::Acquire)==0 && started.elapsed()<Duration::from_secs(5) {std::thread::sleep(Duration::from_millis(5));}
    if mode=="refused-source" {
        let d=preview::diagnostics();
        let refused=ready.load(Ordering::Acquire)==2 && d.source_refusal==8;
        let cleared=controller.clear_wait();
        let inactive=!writepilot_hook::InputBarrier::active(&controller);
        while readings.try_recv().is_ok(){} reader.read_now();
        let fresh=readings.recv_timeout(Duration::from_secs(2)).map_err(|_|())?;
        let exact=fresh.target==reading.target && fresh.field.before=="Many letters" && fresh.field.after.is_empty();
        let stopped=controller.stop();drop(hook);
        let passed=refused && cleared && inactive && exact && stopped;
        std::fs::write("result.json",format!(r#"{{"passed":{},"ready":false,"mode":"refused-source","expected_refusal":{},"source_refusal":{},"exact_source":{},"barrier_inactive":{},"cleared":{},"stopped":{}}}"#,
            passed,refused,d.source_refusal,exact,inactive,cleared,stopped)).map_err(|_|())?;
        return if passed{Ok(())}else{Err(())};
    }
    if ready.load(Ordering::Acquire)!=1 {let _=controller.stop();return Err(());}
    phase(9);
    let g=controller.reservation_geometry(&reading.target,&reading.field.before).ok_or(())?;
    let d=preview::diagnostics();
    let prefix=g.prefix_lines.iter().map(|r|format!("[{},{},{},{}]",r.left,r.top,r.right,r.bottom)).collect::<Vec<_>>().join(",");
    let json=format!(r#"{{"passed":true,"ready":true,"mode":"{}","ready_ms":{},"field":[{},{},{},{}],"prefix_rectangles":[{}],"native_line_step":{},"spawn_phase":"{}","own_job":{},"own_job_flags":{},"own_job_hresult":{}}}"#,
        mode,started.elapsed().as_millis(),g.field.left,g.field.top,g.field.right,g.field.bottom,prefix,
        g.native_line_step.map(|v|v.to_string()).unwrap_or_else(||"null".into()),d.spawn_phase,d.own_job,d.own_job_flags,d.own_job_hresult);
    std::fs::write("ready.json",&json).map_err(|_|())?;
    if mode.starts_with("retain") {
        return retained_height_check(controller,reader,readings,reading,g,&mode,hook,events);
    }
    phase(10);
    if mode=="away" || mode=="eof-away" {
        // Stop and drain the global reader before the outer probe activates the
        // destination. Only its retained synthetic source may be read there.
        drop(reader);
        let until=Instant::now()+Duration::from_secs(2);
        loop {
            match readings.recv_timeout(Duration::from_millis(50)) {
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected)=>break,
                _ if Instant::now()>=until=>return Err(()),
                _=>{},
            }
        }
        std::fs::write("away-ready",[]).map_err(|_|())?;
        let until=Instant::now()+Duration::from_secs(8);
        loop {
            match std::fs::metadata("release-clear") {
                Ok(meta) if meta.is_file() && meta.len()==0=>break,
                Ok(_)=>return Err(()),
                Err(_) if Instant::now()<until=>std::thread::sleep(Duration::from_millis(10)),
                Err(_)=>return Err(()),
            }
        }
        use windows::Win32::{Foundation::HWND,UI::WindowsAndMessaging::{GetForegroundWindow,GetWindowThreadProcessId}};
        let destination=HWND(132686usize as *mut _);
        let mut destination_pid=0;
        unsafe{GetWindowThreadProcessId(destination,Some(&mut destination_pid));}
        let foreground=unsafe{GetForegroundWindow()};
        if foreground!=destination || destination_pid!=24912{return Err(());}
        if mode=="eof-away" {
            std::fs::write("result.json",format!(r#"{{"passed":true,"ready":true,"mode":"eof-away","reader_stopped":true,"foreground_verified":true}}"#)).map_err(|_|())?;
            std::process::exit(0);
        }
        let cleared=controller.clear_wait();
        let stopped=controller.stop();drop(hook);
        let unchanged=unsafe{GetForegroundWindow()}==foreground;
        let passed=cleared&&stopped&&unchanged;
        std::fs::write("result.json",format!(r#"{{"passed":{},"ready":true,"mode":"away","reader_stopped":true,"cleared":{},"stopped":{},"foreground_unchanged":{}}}"#,
            passed,cleared,stopped,unchanged)).map_err(|_|())?;
        return if passed{Ok(())}else{Err(())};
    }
    if mode=="eof" {
        std::fs::write("result.json",&json).map_err(|_|())?;
        // Deliberately skip Rust drops: only the guardian's real pipe EOF can
        // remove the owned native line after this process disappears.
        std::process::exit(0);
    }
    if mode=="clear-space" {
        // Measure a trailing space without making a failed measurement skip
        // cleanup. The outer transaction owns this exact synthetic source.
        let cleared=controller.clear_wait();
        let until=Instant::now()+Duration::from_secs(3);
        let exact=loop {
            while readings.try_recv().is_ok(){} reader.read_now();
            match readings.recv_timeout(Duration::from_millis(500)) {
                Ok(current) if current.target==reading.target && current.field.before==source
                    && current.field.after.is_empty()=>break true,
                _ if Instant::now()>=until=>break false,
                _=>{},
            }
        };
        let stopped=controller.stop();drop(hook);
        let measured=g.native_line_step.is_some_and(|step|step>0);
        let passed=measured&&cleared&&exact&&stopped;
        std::fs::write("result.json",format!(r#"{{"passed":{},"ready":true,"mode":"clear-space","native_line_step":{},"exact_source":{},"cleared":{},"stopped":{}}}"#,
            passed,g.native_line_step.map(|step|step.to_string()).unwrap_or_else(||"null".into()),exact,cleared,stopped)).map_err(|_|())?;
        if passed{return Ok(());}
        // Preserve the closed result above after all normal cleanup completed.
        std::process::exit(1);
    }
    if mode=="expiry" {
        let origin=Arc::new(std::sync::Mutex::new(None::<Instant>));
        controller.set_before_clear(Some(Arc::new(move||{
            let started=*origin.lock().unwrap().get_or_insert_with(Instant::now);
            Arc::new(move||if started.elapsed()>=Duration::from_millis(650){Some(true)}else{None}) as preview::ClearPoll
        })));
    }
    let expected=if mode=="typing" || mode=="expiry" {
        phase(11);
        use windows::Win32::UI::Input::KeyboardAndMouse::*;
        let key=|scan,flags|INPUT{r#type:INPUT_KEYBOARD,Anonymous:INPUT_0{ki:KEYBDINPUT{
            wVk:VIRTUAL_KEY(0),wScan:scan,dwFlags:flags,time:0,dwExtraInfo:0x5750_4f57_4e45_5254,
        }}};
        let mut input=Vec::new();
        if mode=="expiry" {input.push(key(0x2a,KEYEVENTF_SCANCODE));}
        input.extend([key(b'x' as u16,KEYEVENTF_UNICODE),key(b'x' as u16,KEYEVENTF_UNICODE|KEYEVENTF_KEYUP)]);
        if mode=="expiry" {input.push(key(0x2a,KEYEVENTF_SCANCODE|KEYEVENTF_KEYUP));}
        if unsafe{SendInput(&input,size_of::<INPUT>() as i32)}!=input.len() as u32 {return Err(());}
        "Many lettersx"
    } else {phase(11);if !controller.clear_wait(){return Err(());} "Many letters"};
    phase(12);
    let until=Instant::now()+Duration::from_secs(3);
    let passed=loop {
        while readings.try_recv().is_ok(){} reader.read_now();
        let current=readings.recv_timeout(Duration::from_millis(500)).map_err(|_|())?;
        if current.target==reading.target && current.field.before==expected && current.field.after.is_empty(){break true;}
        if Instant::now()>=until{break false;}
    };
    let released=unsafe{windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x10)}>=0;
    phase(13);
    let stopped=controller.stop(); drop(hook);
    std::fs::write("result.json",format!(r#"{{"passed":{},"ready":true,"mode":"{}","exact_source":{},"paired_modifier_released":{},"elapsed_ms":{},"stopped":{}}}"#,passed&&stopped&&released,mode,passed,released,started.elapsed().as_millis(),stopped)).map_err(|_|())?;
    if passed&&stopped&&released {Ok(())}else{Err(())}
}

/// Read-only metadata check. It is callable while another app is foreground;
/// it never reads text, selects a range, focuses a control, or sends input.
#[cfg(windows)]
fn logical_focus(pid:u32,hwnd:isize,app:&str,expected:&[i32])->Result<(),()> {
    use windows::{core::Interface,Win32::{
        Foundation::HWND,
        System::{Com::{CoCreateInstance,CoInitializeEx,CoUninitialize,CLSCTX_INPROC_SERVER,COINIT_MULTITHREADED},
            Ole::{SafeArrayDestroy,SafeArrayGetDim,SafeArrayGetElement,SafeArrayGetLBound,SafeArrayGetUBound,SafeArrayGetVartype},
            Variant::{VARIANT,VT_I4,VT_DISPATCH,VT_BSTR}},
        UI::{Accessibility::{AccessibleObjectFromWindow,CUIAutomation8,IAccessible,IUIAutomation,IUIAutomation2,
                HUIANODE,UiaProviderFromIAccessible,UIA_PFIA_UNWRAP_BRIDGE,UiaNodeFromProvider,UiaNodeRelease,UiaGetRuntimeId,UiaGetPropertyValue,
                UIA_ProcessIdPropertyId,UIA_ClassNamePropertyId},
            WindowsAndMessaging::{GetForegroundWindow,GetWindowThreadProcessId,IsWindow,OBJID_CLIENT}},
    }};
    if !app.eq_ignore_ascii_case("Telegram.exe") || expected.is_empty() || expected.len()>64 {return Err(());}
    let hwnd=HWND(hwnd as *mut _);
    let mut actual_pid=0;
    unsafe{GetWindowThreadProcessId(hwnd,Some(&mut actual_pid));}
    if actual_pid!=pid || !unsafe{IsWindow(Some(hwnd))}.as_bool(){return Err(());}
    unsafe{CoInitializeEx(None,COINIT_MULTITHREADED)}.ok().map_err(|_|())?;
    struct Apartment;
    impl Drop for Apartment{fn drop(&mut self){unsafe{CoUninitialize()};}}
    let _apartment=Apartment;
    let foreground=unsafe{GetForegroundWindow()};
    let mut variant_type=0u16;
    let mut focus_items=0;
    let mut class_matches=false;
    let mut source_process=false;
    let mut mapping_hresult=0;
    let mut unwrap_phase=0;
    let checked=(||->windows::core::Result<bool>{
        let automation:IUIAutomation=unsafe{CoCreateInstance(&CUIAutomation8,None,CLSCTX_INPROC_SERVER)}?;
        let timeout:IUIAutomation2=automation.cast()?;
        unsafe{timeout.SetConnectionTimeout(200)?;timeout.SetTransactionTimeout(200)?;}
        let mut raw=std::ptr::null_mut();
        unsafe{AccessibleObjectFromWindow(hwnd,OBJID_CLIENT.0 as u32,&IAccessible::IID,&mut raw)}?;
        let root:IAccessible=unsafe{Interface::from_raw(raw)};
        let focused=unsafe{root.accFocus()}?;
        variant_type=unsafe{focused.Anonymous.Anonymous.vt.0};
        let (accessible,child)=unsafe{match focused.Anonymous.Anonymous.vt {
            VT_I4=>(root.clone(),focused.Anonymous.Anonymous.Anonymous.lVal),
            VT_DISPATCH=>{
                let dispatch=focused.Anonymous.Anonymous.Anonymous.pdispVal.as_ref().ok_or_else(windows::core::Error::empty)?;
                let accessible:IAccessible=dispatch.cast()?;
                (accessible,0)
            },
            _=>return Ok(false),
        }};
        let runtime=match unsafe{automation.ElementFromIAccessible(&accessible,child)} {
            Ok(element)=>{
                source_process=unsafe{element.CurrentProcessId()}?==pid as i32;
                class_matches=unsafe{element.CurrentClassName()}?.to_string().contains("Ui::InputField::Inner");
                unsafe{element.GetRuntimeId()}?
            },
            Err(error)=>{
                mapping_hresult=error.code().0;
                // ElementFromIAccessible deliberately refuses the UIA-to-MSAA
                // bridge. The core's documented unwrap flag retrieves its
                // original provider; the resulting full runtime ID must still
                // equal the source ID byte for byte, without reconstructing it.
                unwrap_phase=1;
                let provider=unsafe{UiaProviderFromIAccessible(&accessible,child,UIA_PFIA_UNWRAP_BRIDGE)}?;
                let mut node=HUIANODE::default();
                unwrap_phase=2;
                unsafe{UiaNodeFromProvider(&provider,&mut node)}?;
                struct Node(HUIANODE);
                impl Drop for Node{fn drop(&mut self){unsafe{UiaNodeRelease(self.0);}}}
                let node=Node(node);
                unwrap_phase=3;
                let mut process=VARIANT::default();
                let mut class=VARIANT::default();
                unsafe{
                    UiaGetPropertyValue(node.0,UIA_ProcessIdPropertyId.0,&mut process)?;
                    UiaGetPropertyValue(node.0,UIA_ClassNamePropertyId.0,&mut class)?;
                    source_process=process.Anonymous.Anonymous.vt==VT_I4 && process.Anonymous.Anonymous.Anonymous.lVal==pid as i32;
                    class_matches=class.Anonymous.Anonymous.vt==VT_BSTR && class.Anonymous.Anonymous.Anonymous.bstrVal.to_string().contains("Ui::InputField::Inner");
                }
                unwrap_phase=4;
                let mut runtime=std::ptr::null_mut();
                unsafe{UiaGetRuntimeId(node.0,&mut runtime)}?;
                unwrap_phase=5;
                runtime
            },
        };
        struct Array(*mut windows::Win32::System::Com::SAFEARRAY);
        impl Drop for Array{fn drop(&mut self){if !self.0.is_null(){unsafe{let _=SafeArrayDestroy(self.0);}}}}
        let runtime=Array(runtime);
        if runtime.0.is_null() || unsafe{SafeArrayGetDim(runtime.0)}!=1 || unsafe{SafeArrayGetVartype(runtime.0)}?!=VT_I4{return Ok(false);}
        let low=unsafe{SafeArrayGetLBound(runtime.0,1)}?;
        let high=unsafe{SafeArrayGetUBound(runtime.0,1)}?;
        let count=(i64::from(high)-i64::from(low)+1).max(0) as usize;
        focus_items=count;
        if count!=expected.len() || count>64{return Ok(false);}
        for (offset,index) in (low..=high).enumerate(){
            let mut value=0i32;
            unsafe{SafeArrayGetElement(runtime.0,&index,(&mut value as *mut i32).cast())}?;
            if value!=expected[offset]{return Ok(false);}
        }
        Ok(source_process && class_matches)
    })();
    let (matches,hresult)=match checked{Ok(matches)=>(matches,0),Err(error)=>(false,error.code().0)};
    let same_foreground=unsafe{GetForegroundWindow()}==foreground;
    std::fs::write("result.json",format!(r#"{{"passed":{},"read_only":true,"logical_focus_matches":{},"variant_type":{},"runtime_id_items":{},"class_matches":{},"source_process":{},"hresult":{},"mapping_hresult":{},"unwrap_phase":{},"foreground_unchanged":{}}}"#,
        same_foreground,matches,variant_type,focus_items,class_matches,source_process,hresult,mapping_hresult,unwrap_phase,same_foreground)).map_err(|_|())?;
    if same_foreground{Ok(())}else{Err(())}
}

/// Only the already verified synthetic Telegram composer is sampled here. Height
/// is read directly between events, including while acceptance runs elsewhere.
#[cfg(windows)]
fn retained_height_check(controller:writepilot_replace::preview::Controller,reader:writepilot_field::FieldReader,
    readings:std::sync::mpsc::Receiver<writepilot_field::Reading>,initial:writepilot_field::Reading,
    geometry:writepilot_replace::preview::ReservationGeometry,mode:&str,hook:std::sync::Arc<writepilot_hook::Hook>,
    events:std::sync::mpsc::Receiver<writepilot_hook::HookEvent>)->Result<(),()> {
    if mode=="retain-retire" {return retirement_check(controller,reader,readings,initial,hook);}
    use std::{sync::{Arc,atomic::{AtomicU8,Ordering},mpsc},time::{Duration,Instant}};
    use windows::Win32::{System::Com::{CoInitializeEx,CoUninitialize,CoCreateInstance,COINIT_MULTITHREADED,CLSCTX_INPROC_SERVER},
        UI::{Accessibility::{CUIAutomation8,IUIAutomation,UIA_TextPatternId,IUIAutomationTextPattern},
        WindowsAndMessaging::GetForegroundWindow,Input::KeyboardAndMouse::*}};
    let _=unsafe{CoInitializeEx(None,COINIT_MULTITHREADED)}.ok().map_err(|_|())?;
    struct Apartment;impl Drop for Apartment{fn drop(&mut self){unsafe{CoUninitialize()};}}
    let _apartment=Apartment;
    let automation:IUIAutomation=unsafe{CoCreateInstance(&CUIAutomation8,None,CLSCTX_INPROC_SERVER)}.map_err(|_|())?;
    let element=unsafe{automation.GetFocusedElement()}.map_err(|_|())?;
    if unsafe{element.CurrentProcessId()}.map_err(|_|())?!=initial.target.pid as i32
        || !unsafe{element.CurrentClassName()}.map_err(|_|())?.to_string().contains("Ui::InputField::Inner") {return Err(());}
    let pattern:IUIAutomationTextPattern=unsafe{element.GetCurrentPatternAs(UIA_TextPatternId)}.map_err(|_|())?;
    let started=Instant::now();let mut last=started;let mut samples=0u64;let mut max_gap=0u64;
    let baseline=initial.geometry.element.ok_or(())?.bottom-initial.geometry.element.ok_or(())?.top;
    let mut minimum=geometry.field.bottom-geometry.field.top;let first_height=minimum;
    let mut lowest=minimum;let mut violations=0u64;
    if minimum<=baseline{return Err(());}
    let mut sample=|floor:i32|->Result<(),()> {
        let r=unsafe{element.CurrentBoundingRectangle()}.map_err(|_|())?;
        let height=r.bottom-r.top;let now=Instant::now();
        max_gap=max_gap.max(now.duration_since(last).as_micros() as u64);last=now;samples+=1;
        if floor>0 {lowest=lowest.min(height);}
        violations+=u64::from(height<floor);if height<floor{Err(())}else{Ok(())}
    };
    let send_key=|scan:u16|->Result<(),()> {
        let input=[false,true].map(|up|INPUT{r#type:INPUT_KEYBOARD,Anonymous:INPUT_0{ki:KEYBDINPUT{
            wVk:VIRTUAL_KEY(0),wScan:scan,dwFlags:KEYEVENTF_SCANCODE|if up{KEYEVENTF_KEYUP}else{Default::default()},
            time:0,dwExtraInfo:0x5750_4f57_4e45_5254,
        }}});
        (unsafe{SendInput(&input,size_of::<INPUT>() as i32)}==2).then_some(()).ok_or(())
    };
    let wait=|expected:&str,active:bool,floor:i32,sample:&mut dyn FnMut(i32)->Result<(),()>|->Result<writepilot_field::Reading,()> {
        let until=Instant::now()+Duration::from_secs(4);let mut next_read=Instant::now();
        loop {
            sample(floor)?;
            if Instant::now()>=next_read{reader.read_now();next_read=Instant::now()+Duration::from_millis(15);}
            while let Ok(mut current)=readings.try_recv(){
                if current.target!=initial.target{return Err(());}
                if writepilot_replace::preview::canonical(&current.field.before)==expected
                    && ((active && writepilot_replace::preview::canonical(&current.field.after)=="\n\u{a0}".repeat(controller.reservation_geometry(&initial.target,expected).map_or(0,|g|g.additional_lines) as usize))
                        || (!active && current.field.after.is_empty()))
                    && !controller.retained_busy() && controller.project(&mut current) && current.field.after.is_empty() {
                    return Ok(current);
                }
            }
            if Instant::now()>=until{return Err(());}
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let mut max_accept_ms=0u64;
    let result=(||->Result<(),()> {
        phase(30);wait("Many letters",true,minimum,&mut sample)?;
        send_key(0x39)?;let mut current=wait("Many letters ",true,minimum,&mut sample)?;
        if mode=="retain-eof" {
            std::fs::write("result.json",format!(r#"{{"passed":true,"ready":true,"mode":"retain-eof","expected_source_chars":13,"retained_height":{},"max_step_ms":{}}}"#,
                minimum,controller.retained_latency_ms())).map_err(|_|())?;
            std::process::exit(0);
        }
        if mode=="retain-away" || mode=="retain-recover" || mode.starts_with("retain-popup") {return Ok(());}
        phase(31);
        let ready=Arc::new(AtomicU8::new(0));let ack=ready.clone();
        if !controller.reserve(&current,2,Arc::new(||true),Arc::new(move|ok|{ack.store(if ok{1}else{2},Ordering::Release);})){return Err(());}
        let until=Instant::now()+Duration::from_secs(3);
        while ready.load(Ordering::Acquire)==0 && Instant::now()<until{sample(minimum)?;std::thread::sleep(Duration::from_millis(1));}
        if ready.load(Ordering::Acquire)!=1{return Err(());}
        let grown=controller.reservation_geometry(&initial.target,"Many letters ").ok_or(())?;
        minimum=grown.field.bottom-grown.field.top;if minimum<first_height{return Err(());}
        current=wait("Many letters ",true,minimum,&mut sample)?;
        // Burst input exercises packets queued behind an in-flight native read.
        for _ in 0..4 {send_key(0x39)?;}
        let mut burst=String::from("Many letters     ");
        current=wait(&burst,true,minimum,&mut sample)?;
        while burst!="Many letters" {burst.pop();send_key(0x0e)?;current=wait(&burst,true,minimum,&mut sample)?;}
        // Full hook leases are obtained from actual synthetic Tab transitions.
        // No model call and no arbitrary AcceptLease construction is involved.
        let mut expected=String::from("Many letters");
        phase(32);
        for (index,(candidate,word_end)) in [(" synthetic words",10usize),(" words",6usize),("\nline",5usize)].into_iter().enumerate(){
            use writepilot_core::keys::{Command,KeySnapshot,Offered};
            while events.try_recv().is_ok(){}
            hook.publish(KeySnapshot {valid_until:writepilot_hook::now_ms()+5000,
                offered:Some(Offered {lineage:900+index as u64,start:0,words:vec![(word_end,false)],end:candidate.len(),esc:true}),
                ..KeySnapshot::default()});
            // Keep observing height while the hook receives its snapshot.
            let until=Instant::now()+Duration::from_millis(20);
            while Instant::now()<until{sample(minimum)?;std::thread::sleep(Duration::from_millis(1));}
            send_key(0x0f)?;
            let until=Instant::now()+Duration::from_secs(2);
            let (lease,text)=loop {
                sample(minimum)?;
                if let Ok(writepilot_hook::HookEvent::AcceptCommand{lease,command:Command::AcceptWord{from,to,space,..},..})=events.try_recv(){
                    if from!=0 || to!=word_end || space{return Err(());}
                    break (lease,candidate[from..to].to_owned());
                }
                if Instant::now()>=until{return Err(());}
                std::thread::sleep(Duration::from_millis(1));
            };
            let (tx,rx)=mpsc::channel();let accept=controller.clone();let accept_hook=hook.clone();
            let target=initial.target.clone();let before=expected.clone();let inserted=text.clone();
            let accept_started=Instant::now();
            std::thread::spawn(move||{let outcome=accept.accept(&target,&before,&inserted,accept_hook,lease,writepilot_hook::AcceptCancellation::default());let _=tx.send(outcome);});
            // This real physical Space waits in acceptance's original key queue;
            // replay must retain the tail, rather than clear/reinsert it.
            if index==0 {send_key(0x39)?;}
            let until=Instant::now()+Duration::from_secs(4);
            let outcome=loop {
                sample(minimum)?;
                if let Ok(outcome)=rx.try_recv(){break outcome.ok_or(())?;}
                if Instant::now()>=until{return Err(());}
                std::thread::sleep(Duration::from_millis(1));
            };
            max_accept_ms=max_accept_ms.max(accept_started.elapsed().as_millis() as u64);
            if outcome.result.is_err() || outcome.mutation!=writepilot_hook::MutationRisk::Confirmed{return Err(());}
            hook.publish(KeySnapshot::default());hook.finish_accept(lease,false);
            expected.push_str(&text);if index==0 {expected.push(' ');}
            current=wait(&expected,true,minimum,&mut sample)?;
        }
        let _=&mut current;
        phase(33);
        while expected!="Many " {
            expected.pop().ok_or(())?;
            let final_word=expected=="Many ";
            send_key(0x0e)?;
            current=wait(&expected,!final_word,if final_word{0}else{minimum},&mut sample)?;
        }
        if writepilot_hook::InputBarrier::active(&controller) || !current.field.after.is_empty(){return Err(());}
        Ok(())
    })();
    // The outer transaction owns any failure cleanup. The controller still must
    // attempt its exact owned tail before returning a closed result.
    drop(sample);
    if (mode=="retain-away" || mode=="retain-recover" || mode.starts_with("retain-popup")) && result.is_ok(){
        drop(reader);
        let until=Instant::now()+Duration::from_secs(2);
        while Instant::now()<until {match readings.recv_timeout(Duration::from_millis(20)) {
            Err(mpsc::RecvTimeoutError::Disconnected)=>break,_=>{},
        }}
        if mode.starts_with("retain-popup") {
            phase(34);
            use windows::Win32::{Foundation::{HWND,LPARAM,WPARAM},UI::{Accessibility::UIA_MenuControlTypeId,
                WindowsAndMessaging::{GetWindowThreadProcessId,IsWindowVisible,SendMessageTimeoutW,SMTO_ABORTIFHUNG,SMTO_BLOCK,WM_CONTEXTMENU}}};
            let g=controller.reservation_geometry(&initial.target,"Many letters ").ok_or(())?;
            if unsafe{GetForegroundWindow()}.0 as isize!=initial.target.foreground{return Err(());}
            let focused=unsafe{automation.GetFocusedElement()}.map_err(|_|())?;
            if !unsafe{automation.CompareElements(&focused,&element)}.map_err(|_|())?.as_bool(){return Err(());}
            let document=unsafe{pattern.DocumentRange()}.map_err(|_|())?;
            let expected=format!("Many letters {}","\n\u{a0}".repeat(g.additional_lines as usize));
            if writepilot_replace::preview::canonical(&unsafe{document.GetText(64)}.map_err(|_|())?.to_string())!=expected{return Err(());}
            let selection=unsafe{pattern.GetSelection()}.map_err(|_|())?;
            if unsafe{selection.Length()}.map_err(|_|())?!=1{return Err(());}
            let caret=unsafe{selection.GetElement(0)}.map_err(|_|())?;
            use windows::Win32::UI::Accessibility::{TextPatternRangeEndpoint_Start as START,TextPatternRangeEndpoint_End as END};
            if unsafe{caret.CompareEndpoints(START,&caret,END)}.map_err(|_|())?!=0{return Err(());}
            let prefix=unsafe{document.Clone()}.map_err(|_|())?;
            unsafe{prefix.MoveEndpointByRange(END,&caret,START)}.map_err(|_|())?;
            if writepilot_replace::preview::canonical(&unsafe{prefix.GetText(64)}.map_err(|_|())?.to_string())!="Many letters "{return Err(());}
            let mut reply=0;
            // Qt6112's mouse ContextMenu path uses MSG.pt/GetCursorPos, not our
            // supplied point. The documented -1 keyboard path targets the exact
            // focused synthetic editor and does not depend on the user's cursor state.
            let _=unsafe{SendMessageTimeoutW(HWND(initial.target.focus as *mut _),WM_CONTEXTMENU,WPARAM(initial.target.focus as usize),LPARAM(-1),SMTO_ABORTIFHUNG|SMTO_BLOCK,200,Some(&mut reply))};
            let until=Instant::now()+Duration::from_secs(2);
            let popup=loop {
                let popup=unsafe{GetForegroundWindow()};let mut pid=0;
                unsafe{GetWindowThreadProcessId(popup,Some(&mut pid));}
                if popup.0 as isize!=initial.target.foreground && pid==initial.target.pid {
                    if let Ok(menu)=unsafe{automation.ElementFromHandle(popup)} {
                        if unsafe{menu.CurrentControlType()}.ok()==Some(UIA_MenuControlTypeId)
                            && unsafe{menu.CurrentClassName()}.ok().is_some_and(|c|c.to_string()=="class Ui::PopupMenu") {break popup;}
                    }
                }
                if Instant::now()>=until{return Err(());}
                std::thread::sleep(Duration::from_millis(2));
            };
            phase(35);
            if mode=="retain-popup-altf4" {
                let input=[(0x38,false),(0x3e,false),(0x3e,true),(0x38,true)].map(|(scan,up)|INPUT{r#type:INPUT_KEYBOARD,Anonymous:INPUT_0{ki:KEYBDINPUT{
                    wVk:VIRTUAL_KEY(0),wScan:scan,dwFlags:KEYEVENTF_SCANCODE|if up{KEYEVENTF_KEYUP}else{Default::default()},time:0,dwExtraInfo:0x5750_4f57_4e45_5254,
                }}});
                if unsafe{SendInput(&input,size_of::<INPUT>() as i32)}!=4{return Err(());}
            }else{send_key(0x01)?;}
            let until=Instant::now()+Duration::from_secs(4);
            while writepilot_hook::InputBarrier::active(&controller) && Instant::now()<until{std::thread::sleep(Duration::from_millis(2));}
            let closed=!unsafe{IsWindowVisible(popup)}.as_bool();
            let text=unsafe{pattern.DocumentRange()}.and_then(|r|unsafe{r.GetText(64)}).map_err(|_|())?.to_string();
            let exact=writepilot_replace::preview::canonical(&text)=="Many letters ";
            let foreground=unsafe{GetForegroundWindow()}.0 as isize==initial.target.foreground;
            let cleared=controller.clear_wait();let stopped=controller.stop();
            let released=unsafe{GetAsyncKeyState(0x12)}>=0;
            let passed=closed&&exact&&foreground&&cleared&&stopped&&released;
            let diagnostic=writepilot_replace::preview::diagnostics();
            std::fs::write("result.json",format!(r#"{{"passed":{},"ready":true,"mode":"{}","menu_closed":{},"source_exact":{},"source_foreground":{},"cleared":{},"stopped":{},"paired_modifier_released":{},"popup_requests":{},"popup_jobs":{},"popup_stage":{},"popup_hresult":{},"popup_property_vt":{},"popup_pattern_hresult":{},"popup_pattern_present":{}}}"#,
                passed,mode,closed,exact,foreground,cleared,stopped,released,diagnostic.popup_requests,diagnostic.popup_jobs,diagnostic.popup_stage,diagnostic.popup_hresult,diagnostic.popup_property_vt,diagnostic.popup_pattern_hresult,diagnostic.popup_pattern_present)).map_err(|_|())?;
            return if passed{Ok(())}else{std::process::exit(1)};
        }
        let ready_file=if mode=="retain-recover" {"recovery-ready"}else{"away-ready"};
        let release_file=if mode=="retain-recover" {"release-recovery"}else{"release-clear"};
        std::fs::write(ready_file,[]).map_err(|_|())?;
        let until=Instant::now()+Duration::from_secs(20);
        while std::fs::metadata(release_file).is_err(){if Instant::now()>=until{return Err(());}std::thread::sleep(Duration::from_millis(10));}
        let foreground=unsafe{GetForegroundWindow()};
        if mode=="retain-recover" {
            if foreground.0 as isize!=initial.target.foreground{return Err(());}
            let source=controller.reservation_geometry(&initial.target,"Many letters ").ok_or(())?;
            let row=source.prefix_lines.last().ok_or(())?;
            let (x,y)=(row.left+1,row.top+1);
            let sx=unsafe{windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_XVIRTUALSCREEN)};
            let sy=unsafe{windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_YVIRTUALSCREEN)};
            let sw=unsafe{windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_CXVIRTUALSCREEN)}.max(2);
            let sh=unsafe{windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_CYVIRTUALSCREEN)}.max(2);
            let inputs=[MOUSEEVENTF_LEFTDOWN,MOUSEEVENTF_LEFTUP].map(|flags|INPUT{r#type:INPUT_MOUSE,Anonymous:INPUT_0{mi:MOUSEINPUT{
                dx:(((x-sx) as i64*65535)/(sw-1) as i64) as i32,dy:(((y-sy) as i64*65535)/(sh-1) as i64) as i32,
                dwFlags:flags|MOUSEEVENTF_ABSOLUTE|MOUSEEVENTF_VIRTUALDESK|MOUSEEVENTF_MOVE,time:0,mouseData:0,dwExtraInfo:0x5750_4f57_4e45_5254,
            }}});
            if unsafe{SendInput(&inputs,size_of::<INPUT>() as i32)}!=2{return Err(());}
            let until=Instant::now()+Duration::from_secs(4);
            while writepilot_hook::InputBarrier::active(&controller) && Instant::now()<until{std::thread::sleep(Duration::from_millis(2));}
            let focused=unsafe{automation.GetFocusedElement()}.map_err(|_|())?;
            let source_focus=unsafe{automation.CompareElements(&focused,&element)}.map_err(|_|())?.as_bool();
            let cleared=controller.clear_wait();let stopped=controller.stop();
            let text=unsafe{pattern.DocumentRange()}.and_then(|r|unsafe{r.GetText(64)}).map_err(|_|())?.to_string();
            let exact=writepilot_replace::preview::canonical(&text)=="Many letters ";
            let passed=source_focus&&cleared&&stopped&&exact;
            std::fs::write("result.json",format!(r#"{{"passed":{},"ready":true,"mode":"retain-recover","source_exact":{},"source_focus_restored":{},"cleared":{},"stopped":{}}}"#,
                passed,exact,source_focus,cleared,stopped)).map_err(|_|())?;
            return if passed{Ok(())}else{std::process::exit(1)};
        }
        if foreground.0 as isize==initial.target.foreground{return Err(());}
        let cleared=controller.clear_wait();let stopped=controller.stop();
        let source=unsafe{pattern.DocumentRange()}.and_then(|r|unsafe{r.GetText(64)}).map_err(|_|())?.to_string();
        let exact=writepilot_replace::preview::canonical(&source)=="Many letters ";
        let unchanged=unsafe{GetForegroundWindow()}==foreground;
        let passed=cleared&&stopped&&exact&&unchanged;
        std::fs::write("result.json",format!(r#"{{"passed":{},"ready":true,"mode":"retain-away","source_exact":{},"foreground_unchanged":{},"cleared":{},"stopped":{}}}"#,
            passed,exact,unchanged,cleared,stopped)).map_err(|_|())?;
        return if passed{Ok(())}else{std::process::exit(1)};
    }
    let cleared=controller.clear_wait();let stopped=controller.stop();drop(hook);
    let passed=result.is_ok()&&violations==0&&cleared&&stopped;
    std::fs::write("result.json",format!(r#"{{"passed":{},"ready":true,"mode":"retain","source_exact":{},"height_before":{},"height_reserved":{},"minimum_sampled_height":{},"height_violations":{},"samples":{},"maximum_sample_gap_us":{},"max_step_ms":{},"max_accept_ms":{},"elapsed_ms":{},"cleared":{},"stopped":{}}}"#,
        passed,result.is_ok(),baseline,first_height,lowest,violations,samples,max_gap,controller.retained_latency_ms(),max_accept_ms,started.elapsed().as_millis(),cleared,stopped)).map_err(|_|())?;
    if passed{Ok(())}else{std::process::exit(1)}
}

#[cfg(windows)]
fn retirement_check(controller:writepilot_replace::preview::Controller,reader:writepilot_field::FieldReader,
    readings:std::sync::mpsc::Receiver<writepilot_field::Reading>,initial:writepilot_field::Reading,
    hook:std::sync::Arc<writepilot_hook::Hook>)->Result<(),()> {
    use std::{sync::{Arc,atomic::{AtomicBool,Ordering}},time::{Duration,Instant}};
    use writepilot_replace::preview;
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    phase(36);
    let allow=Arc::new(AtomicBool::new(true));let signal=allow.clone();
    controller.set_before_clear(Some(Arc::new(move||{let signal=signal.clone();Arc::new(move||Some(signal.load(Ordering::Acquire))) as preview::ClearPoll})));
    struct ReleaseFence(Arc<AtomicBool>);impl Drop for ReleaseFence{fn drop(&mut self){self.0.store(true,Ordering::Release);}}
    let _release=ReleaseFence(allow.clone());
    let entered=Arc::new(AtomicBool::new(false));let staged=entered.clone();
    if !controller.reserve(&initial,2,Arc::new(move||{staged.store(true,Ordering::Release);false}),Arc::new(|_|{})){return Err(());}
    let until=Instant::now()+Duration::from_secs(2);
    while !entered.load(Ordering::Acquire) && Instant::now()<until{std::thread::sleep(Duration::from_millis(1));}
    if !entered.load(Ordering::Acquire){return Err(());}
    allow.store(false,Ordering::Release);
    // Cancels a pending replacement while the old guardian tail is still live.
    let refused=!controller.stop();let pending=preview::retirement_pending();
    let old=Arc::downgrade(&hook);drop(hook);
    let held=old.upgrade().is_some();
    let (duplicate,_events)=writepilot_hook::Hook::start();
    let duplicate_refused=!duplicate.owns_capture();
    let duplicate_barrier_refused=!duplicate.set_input_barrier(Arc::new(controller.clone()));drop(duplicate);
    let input=[false,true].map(|up|INPUT{r#type:INPUT_KEYBOARD,Anonymous:INPUT_0{ki:KEYBDINPUT{
        wVk:VIRTUAL_KEY(0),wScan:0x39,dwFlags:KEYEVENTF_SCANCODE|if up{KEYEVENTF_KEYUP}else{Default::default()},time:0,dwExtraInfo:0x5750_4f57_4e45_5254,
    }}});
    if unsafe{SendInput(&input,size_of::<INPUT>() as i32)}!=2{return Err(());}
    std::thread::sleep(Duration::from_millis(50));
    while readings.try_recv().is_ok(){}reader.read_now();
    let current=readings.recv_timeout(Duration::from_secs(2)).map_err(|_|())?;
    let blocked=current.target==initial.target && current.field.before=="Many letters"
        && preview::canonical(&current.field.after)=="\n\u{a0}";
    allow.store(true,Ordering::Release);
    let until=Instant::now()+Duration::from_secs(4);
    while (preview::retirement_pending() || old.upgrade().is_some()) && Instant::now()<until{std::thread::sleep(Duration::from_millis(2));}
    let released=!preview::retirement_pending() && old.upgrade().is_none();
    let until=Instant::now()+Duration::from_secs(3);
    let exact=loop {
        while readings.try_recv().is_ok(){}reader.read_now();
        if let Ok(current)=readings.recv_timeout(Duration::from_millis(200)){
            if current.target==initial.target && current.field.before=="Many letters " && current.field.after.is_empty(){break true;}
        }
        if Instant::now()>=until{break false;}
    };
    let (replacement,_replacement_events)=writepilot_hook::Hook::start();let replacement=Arc::new(replacement);
    let reacquired=replacement.owns_capture();let fresh=preview::Controller::start();
    let rebound=replacement.set_input_barrier(Arc::new(fresh.clone())) && fresh.bind_hook(&replacement);
    let stopped=fresh.stop();drop(replacement);
    let passed=refused&&pending&&held&&duplicate_refused&&duplicate_barrier_refused&&blocked&&released&&exact&&reacquired&&rebound&&stopped;
    std::fs::write("result.json",format!(r#"{{"passed":{},"ready":true,"mode":"retain-retire","stop_refused":{},"quarantined":{},"old_hook_retained":{},"duplicate_hook_refused":{},"duplicate_barrier_refused":{},"input_blocked":{},"old_owner_released":{},"source_exact":{},"hook_reacquired":{},"barrier_rebound":{},"stopped":{}}}"#,
        passed,refused,pending,held,duplicate_refused,duplicate_barrier_refused,blocked,released,exact,reacquired,rebound,stopped)).map_err(|_|())?;
    if passed{Ok(())}else{std::process::exit(1)}
}
