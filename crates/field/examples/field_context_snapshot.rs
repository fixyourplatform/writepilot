//! Explicitly scoped, read-only field evidence. No input, clipboard, engine or
//! persistence. Output contains counts/geometry and comparisons to public fixture
//! strings only; field text and accessible names are never printed.
#[cfg(not(windows))]
fn main() { eprintln!("Windows desktop required"); std::process::exit(2); }
#[cfg(windows)]
fn main() {
    use std::{time::{Duration, Instant}, sync::mpsc};
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    use writepilot_field::{FieldEvent, FieldReader, Rect};
    let args: Vec<_> = std::env::args().skip(1).collect();
    let endpoints = args.len() == 8 && args[6] == "--endpoints" && args[7] == "1";
    if !(args.len() == 6 || endpoints) || args[0] != "--pid" || args[2] != "--app" || args[4] != "--desktop-test" || args[5] != "1" {
        eprintln!("explicit --pid N --app NAME --desktop-test 1 required"); std::process::exit(2);
    }
    let pid: u32 = args[1].parse().expect("numeric process scope");
    let app = &args[3];
    if !["msedge.exe", "Gemini.exe", "Telegram.exe", "AyuGram.exe", "ChatGPT.exe", "claude.exe"].iter().any(|s| s.eq_ignore_ascii_case(app)) {
        eprintln!("process outside the allowed app scope"); std::process::exit(2);
    }
    let window = unsafe { GetForegroundWindow() };
    let mut actual_pid = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut actual_pid)); }
    if pid == 0 || pid != actual_pid { eprintln!("foreground process mismatch"); std::process::exit(2); }
    if endpoints { endpoint_evidence(window); return; }
    let (reader, events) = FieldReader::start_scoped_with_events(pid, window.0 as isize);
    let deadline = Instant::now() + Duration::from_secs(3);
    reader.read_now();
    while Instant::now() < deadline {
        let event = events.recv_timeout(Duration::from_millis(100));
        let Ok(FieldEvent::Reading(r)) = event else {
            if matches!(event, Err(mpsc::RecvTimeoutError::Disconnected)) { break; }
            reader.read_now(); continue;
        };
        if r.target.pid != pid || !r.field.app.eq_ignore_ascii_case(app) || r.target.foreground != window.0 as isize
            || unsafe { GetForegroundWindow() } != window { continue; }
        let rect = |r: Option<Rect>| r.map_or_else(|| "null".into(), |r| format!("[{},{},{},{}]",r.left,r.top,r.right-r.left,r.bottom-r.top));
        let actual_fixture = r.field.before.clone() + &r.field.after;
        let clean_empty = r.field.before.trim().is_empty() && r.field.after.trim().is_empty();
        let real_exact = actual_fixture == "Many real words for this input";
        let readonly_exact = actual_fixture == "Dictate Chat Task Turn on settings and additional interface controls";
        // This isolated in-memory boundary probe only accepts one public fixture
        // literal. No store/engine is created and no arbitrary field text is emitted.
        let readonly_recorded = if readonly_exact {
            let mut recorder=writepilot_core::personal::record::Recorder::new();
            let settings=writepilot_core::suggest::Settings { record:true,record_unaccepted:true,..Default::default() };
            (recorder.on_field(&r.field,&settings).is_some()
                || recorder.on_focus_lost(&settings).is_some()).to_string()
        } else { "null".into() };

        let unreadable_reason = r.unreadable_reason().map_or_else(
            || "null".into(),
            |reason| format!("\"{}\"", reason.code()),
        );
        println!(concat!("{{\"snapshot\":true,\"readable\":{},\"unreadable_reason\":{},\"before_utf16\":{},\"after_utf16\":{},",
            "\"clean_empty\":{},\"synthetic_real_exact\":{},\"read_only\":{},\"password\":{},",
            "\"synthetic_readonly_exact\":{},\"synthetic_readonly_recorded\":{},\"has_selection\":{},\"caret\":{},",
            "\"field\":{},\"line\":{},\"line_before\":{},\"points\":{},\"dpi\":{}}}"),
            r.field.readable,unreadable_reason,r.field.before.encode_utf16().count(),r.field.after.encode_utf16().count(),
            clean_empty,real_exact,r.field.read_only,r.field.password,readonly_exact,readonly_recorded,r.field.has_selection,rect(r.geometry.caret),rect(r.geometry.element),rect(r.geometry.line),
            rect(r.geometry.line_before.as_ref().map(|(r,_)| *r)),
            r.geometry.font.and_then(|f|f.points).map_or_else(|| "null".into(),|p|p.to_string()),r.geometry.dpi.unwrap_or(96));
        return;
    }
    eprintln!("scoped field unavailable"); std::process::exit(1);
}

#[cfg(windows)]
fn endpoint_evidence(window: windows::Win32::Foundation::HWND) {
    use windows::{core::BOOL, Win32::{System::Com::{CoInitializeEx,COINIT_MULTITHREADED,CoCreateInstance,CLSCTX_INPROC_SERVER},UI::Accessibility::*}};
    // Endpoint metadata and at most one UTF-16 unit of an independently scoped
    // boundary gap; only its length is reported. No ValuePattern or field text.
    unsafe {
        CoInitializeEx(None,COINIT_MULTITHREADED).ok().expect("COM");
        let a: IUIAutomation=CoCreateInstance(&CUIAutomation8,None,CLSCTX_INPROC_SERVER).expect("UIA");
        let e=a.GetFocusedElement().expect("focused element");
        let root=a.ElementFromHandle(window).expect("bound window");
        let walker=a.RawViewWalker().expect("walker");let mut node=Some(e.clone());let mut belongs=false;
        for _ in 0..64 {let Some(n)=node else {break};if a.CompareElements(&n,&root).is_ok_and(|v|v.as_bool()){belongs=true;break};node=walker.GetParentElement(&n).ok();}
        if !belongs { eprintln!("element outside bound window");std::process::exit(2); }
        let p:IUIAutomationTextPattern=e.GetCurrentPatternAs(UIA_TextPatternId).expect("text pattern");
        let doc=p.DocumentRange().expect("document");
        let own=p.RangeFromChild(&e).ok();
        let selections=p.GetSelection().expect("selection");
        let selected=selections.GetElement(0).ok();
        let active=e.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id).ok().and_then(|p| {
            let mut active=BOOL(0);p.GetCaretRange(&mut active).ok().filter(|_|active.as_bool()) });
        let selected_in_field=selected.as_ref().is_some_and(|s| {
            let mut node=s.GetEnclosingElement().ok();
            for _ in 0..64 {let Some(n)=node else{return false};if a.CompareElements(&n,&e).is_ok_and(|v|v.as_bool()){return true};node=walker.GetParentElement(&n).ok();}false
        });
        let gap_units=selected.as_ref().filter(|_|selected_in_field).and_then(|s| {
            let gap=doc.Clone().ok()?;
            gap.MoveEndpointByRange(TextPatternRangeEndpoint_Start,&doc,TextPatternRangeEndpoint_End).ok()?;
            gap.MoveEndpointByRange(TextPatternRangeEndpoint_End,s,TextPatternRangeEndpoint_Start).ok()?;
            gap.GetText(1).ok().map(|v|v.len())
        }).map_or_else(||"null".into(),|v|v.to_string());
        let compare=|doc:&IUIAutomationTextRange,caret:Option<&IUIAutomationTextRange>| {
            let Some(caret)=caret else{return "null".into()};
            let value=|v:windows::core::Result<i32>|v.map_or_else(|_|"null".into(),|v|v.to_string());
            format!("[{},{}]",value(doc.CompareEndpoints(TextPatternRangeEndpoint_Start,caret,TextPatternRangeEndpoint_Start)),value(doc.CompareEndpoints(TextPatternRangeEndpoint_End,caret,TextPatternRangeEndpoint_End)))
        };
        println!("{{\"counts_only\":true,\"selection_count\":{},\"selected_in_field\":{},\"gap_utf16\":{},\"doc_active\":{},\"doc_selected\":{},\"own_active\":{},\"own_selected\":{}}}",
            selections.Length().unwrap_or(-1),selected_in_field,gap_units,compare(&doc,active.as_ref()),compare(&doc,selected.as_ref()),own.as_ref().map_or_else(||"null".into(),|o|compare(o,active.as_ref())),own.as_ref().map_or_else(||"null".into(),|o|compare(o,selected.as_ref())));
    }
}
