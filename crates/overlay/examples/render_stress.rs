//! Bounded native-renderer stress on the Sandbox desktop, without screen capture:
//! `render_stress [--renderer layered] [--seconds 120]`
//! progress.jsonl is flushed before/after each command; native heap termination remains visible
//! in the process exit code. Completion means no crash was observed, not visual correctness.

#[cfg(not(windows))]
fn main() {
    eprintln!("render_stress needs Windows Sandbox");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    if let Err(error) = win::run() {
        eprintln!("render_stress: {error}");
        std::process::exit(1);
    }
}

#[cfg(any(windows, test))]
mod scenario {
    use overlay::{FieldFont, Placement, Rect, Request, Rgba};

    const CHUNKS: [&str; 24] = [
        "A",
        " synthetic",
        " sentence",
        " grows",
        " smoothly",
        " while",
        " the",
        " field",
        " wraps",
        " and",
        " shrinks",
        ".",
        " Новый",
        " пример",
        " содержит",
        " слова",
        " и",
        " эмодзи",
        " 🙂",
        " with",
        " accents",
        " e\u{301}",
        " and",
        " tails",
    ];

    pub fn request(iteration: usize) -> Request {
        let step = iteration % 64;
        let variant = iteration / 64 % 6;
        let (dpi, width, height, placement) = match variant {
            0 => (216, 360, 240, Placement::Inline),
            1 => (96, 640, 150, Placement::Inline),
            2 => (216, 600, 70, Placement::Inline),
            3 => (216, 520, 210, Placement::Mirror),
            4 => (96, 270, 160, Placement::Mirror),
            _ => (216, 720, 260, Placement::Inline),
        };
        // Appended chunks retain the existing prefix; acceptance removes complete UTF-8 chunks,
        // including surrogate-pair and combining-character cases after conversion to DirectWrite.
        let text = if step < 24 {
            CHUNKS[..step + 1].concat()
        } else if step < 48 {
            CHUNKS[step - 24..].concat()
        } else {
            CHUNKS[..step - 47].concat()
        };
        let accepted = step.saturating_sub(24).min(23) as i32;
        let field = Rect {
            x: 130,
            y: 380,
            w: width,
            h: height,
        };
        let line_height = if dpi == 216 { 54 } else { 24 };
        let caret = Rect {
            x: field.x + 24 + accepted % 6 * 12,
            y: field.y + 12,
            w: 1,
            h: line_height,
        };
        Request {
            field_id: 0,
            text,
            caret: Some(caret),
            field,
            dpi,
            placement,
            font: Some(FieldFont {
                family: "Segoe UI".into(),
                size_pt: 14.0,
                weight: 400,
                italic: false,
                color: Some(Rgba::rgb(0, 0, 0)),
                guessed: false,
            }),
            line: Some(Rect {
                x: field.x + 12,
                y: caret.y,
                w: field.w - 24,
                h: line_height,
            }),
            line_before: None,
            line_step: Some(line_height),
            pixel_fit: None,
            free_lines_below: None,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn stream_grows_then_accepts_a_prefix_without_corrupting_unicode() {
            for step in 1..24 {
                assert!(request(step).text.starts_with(&request(step - 1).text));
            }
            for step in 25..48 {
                assert!(request(step - 1).text.ends_with(&request(step).text));
            }
            assert!(request(23).text.contains('🙂'));
            assert_eq!(request(47).text, " tails");
        }

        #[test]
        fn schedule_exercises_both_dpis_and_placements_without_screen_reads() {
            let cases: Vec<_> = (0..6).map(|case| request(case * 64)).collect();
            assert!(cases.iter().any(|r| r.dpi == 96));
            assert!(cases.iter().any(|r| r.dpi == 216));
            assert!(cases.iter().any(|r| r.placement == Placement::Mirror));
            assert!(
                cases
                    .iter()
                    .any(|r| r.placement == Placement::Inline && r.field.h > 200)
            );
            assert!(
                cases
                    .iter()
                    .all(|r| r.pixel_fit.is_none() && r.line_before.is_none())
            );
        }
    }
}

#[cfg(windows)]
mod win {
    use super::scenario;
    use overlay::{Frame, Overlay, Placement, Renderer};
    use std::{
        fs::{self, File},
        io::Write,
        thread,
        time::{Duration, Instant},
    };
    use windows::{
        Win32::{
            Foundation::{HWND, LPARAM, LRESULT, WPARAM},
            Graphics::Gdi::{GetStockObject, HBRUSH, WHITE_BRUSH},
            System::LibraryLoader::GetModuleHandleW,
            UI::{
                HiDpi::{
                    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
                },
                WindowsAndMessaging::{
                    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW,
                    MSG, PM_REMOVE, PeekMessageW, RegisterClassW, TranslateMessage, WNDCLASSW,
                    WS_CHILD, WS_EX_NOACTIVATE, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
                },
            },
        },
        core::{PCWSTR, w},
    };

    struct Host(HWND);
    impl Drop for Host {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }
    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }
    fn host() -> Result<Host, String> {
        // SAFETY: all windows belong to this thread and contain only constant synthetic text.
        unsafe {
            let module = GetModuleHandleW(None).map_err(|e| e.to_string())?;
            let class = WNDCLASSW {
                hInstance: module.into(),
                lpfnWndProc: Some(proc),
                lpszClassName: w!("WritePilotRenderStress"),
                hbrBackground: HBRUSH(GetStockObject(WHITE_BRUSH).0),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err("RegisterClassW failed".into());
            }
            let host = Host(
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                    w!("WritePilotRenderStress"),
                    w!("Synthetic render stress"),
                    WS_POPUP | WS_VISIBLE,
                    100,
                    100,
                    1000,
                    700,
                    None,
                    None,
                    Some(module.into()),
                    None,
                )
                .map_err(|e| e.to_string())?,
            );
            CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("EDIT"),
                w!("Synthetic field; no screen capture or input"),
                WS_CHILD | WS_VISIBLE,
                30,
                280,
                720,
                270,
                Some(host.0),
                None,
                Some(module.into()),
                None,
            )
            .map_err(|e| e.to_string())?;
            Ok(host)
        }
    }
    fn pump_until(until: Instant) {
        loop {
            // SAFETY: dispatch only this thread's own message queue.
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if Instant::now() >= until {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }
    fn log(file: &mut File, line: &str) -> Result<(), String> {
        writeln!(file, "{line}")
            .and_then(|()| file.flush())
            .map_err(|e| e.to_string())
    }
    fn command(
        overlay: &Overlay,
        file: &mut File,
        started: Instant,
        iteration: usize,
        op: &str,
        send: impl FnOnce(&Overlay) -> u64,
    ) -> Result<Frame, String> {
        log(
            file,
            &format!(
                "{{\"event\":\"begin\",\"iteration\":{iteration},\"op\":\"{op}\",\"ms\":{},\"renderer\":\"{}\"}}",
                started.elapsed().as_millis(),
                overlay.status().renderer.name()
            ),
        )?;
        let frame = overlay
            .wait_frame(send(overlay), Duration::from_secs(3))
            .map_err(|error| format!("iteration {iteration}, {op}: {error}"))?;
        let status = overlay.status();
        if let Some(error) = status.last_error {
            return Err(format!("iteration {iteration}, {op}: {error}"));
        }
        log(
            file,
            &format!(
                "{{\"event\":\"end\",\"iteration\":{iteration},\"op\":\"{op}\",\"ms\":{},\"renderer\":\"{}\",\"frames\":{},\"wrapped\":{},\"visible\":{},\"device_losses\":{}}}",
                started.elapsed().as_millis(),
                status.renderer.name(),
                status.frames,
                frame.wrapped,
                frame.visible,
                status.device_losses
            ),
        )?;
        Ok(frame)
    }
    pub fn run() -> Result<(), String> {
        let args: Vec<_> = std::env::args().skip(1).collect();
        let (mut renderer, mut seconds) = (Renderer::DComp, 120_u64);
        let mut i = 0;
        while i < args.len() {
            let value = args.get(i + 1).ok_or("option needs a value")?;
            match args[i].as_str() {
                "--renderer" => {
                    renderer = match value.as_str() {
                        "dcomp" => Renderer::DComp,
                        "layered" => Renderer::Layered,
                        _ => return Err("--renderer needs dcomp or layered".into()),
                    }
                }
                "--seconds" => {
                    seconds = value.parse().map_err(|_| "invalid seconds")?;
                    if !(1..=120).contains(&seconds) {
                        return Err("--seconds must be 1..120".into());
                    }
                }
                _ => return Err(format!("unknown option {}", args[i])),
            }
            i += 2;
        }
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
            .map_err(|e| e.to_string())?;
        let waiting = Instant::now();
        while unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) }.is_err() {
            if waiting.elapsed() > Duration::from_secs(30) {
                return Err("Sandbox shell not ready".into());
            }
            thread::sleep(Duration::from_millis(250));
        }
        let host = host()?;
        let mut file = File::create("progress.jsonl").map_err(|e| e.to_string())?;
        log(
            &mut file,
            &format!(
                "{{\"event\":\"starting\",\"renderer\":\"{}\",\"seconds\":{seconds},\"capture\":false}}",
                renderer.name()
            ),
        )?;
        let overlay = Overlay::start(renderer).map_err(|e| format!("{e:?}"))?;
        if overlay.status().renderer != renderer {
            return Err(format!(
                "requested renderer unavailable: {:?}",
                overlay.status().fallback_reason
            ));
        }
        let started = Instant::now();
        let (mut iteration, mut wrapped, mut inline, mut mirror) = (0, 0, 0, 0);
        let mut recoveries = 0;
        while started.elapsed() < Duration::from_secs(seconds) {
            let tick = Instant::now();
            let request = scenario::request(iteration);
            log(
                &mut file,
                &format!(
                    "{{\"event\":\"request\",\"iteration\":{iteration},\"dpi\":{},\"field_wh\":[{},{}],\"utf16_length\":{},\"mirror_requested\":{}}}",
                    request.dpi,
                    request.field.w,
                    request.field.h,
                    request.text.encode_utf16().count(),
                    request.placement == Placement::Mirror
                ),
            )?;
            match iteration % 64 {
                18 | 40 => {
                    command(
                        &overlay,
                        &mut file,
                        started,
                        iteration,
                        "hide",
                        Overlay::hide,
                    )?;
                    pump_until(Instant::now() + Duration::from_millis(30));
                }
                58 => {
                    command(
                        &overlay,
                        &mut file,
                        started,
                        iteration,
                        "hide_at_once",
                        Overlay::hide_at_once,
                    )?;
                }
                _ => {}
            }
            let frame = command(&overlay, &mut file, started, iteration, "show", |o| {
                o.show(request)
            })?;
            wrapped += usize::from(frame.wrapped);
            inline += usize::from(frame.kind == Some(Placement::Inline));
            mirror += usize::from(frame.kind == Some(Placement::Mirror));
            if overlay.status().renderer != renderer {
                return Err(format!("renderer changed at iteration {iteration}"));
            }
            if iteration % 256 == 32 {
                let before = overlay.status();
                let recovered = command(
                    &overlay,
                    &mut file,
                    started,
                    iteration,
                    "simulate_device_loss",
                    Overlay::simulate_device_loss,
                )?;
                let after = overlay.status();
                if !recovered.visible
                    || after.renderer != renderer
                    || after.device_losses <= before.device_losses
                    || after.device_recreations <= before.device_recreations
                {
                    return Err(format!(
                        "device loss did not recover the visible frame at iteration {iteration}"
                    ));
                }
                recoveries += 1;
            }
            if iteration % 16 == 0 {
                println!(
                    "iteration={iteration} elapsed_ms={} renderer={} wrapped={wrapped} inline={inline} mirror={mirror}",
                    started.elapsed().as_millis(),
                    renderer.name()
                );
                std::io::stdout().flush().map_err(|e| e.to_string())?;
            }
            iteration += 1;
            pump_until(tick + Duration::from_millis(16));
        }
        if recoveries == 0 {
            return Err("stress ended before exercising device recovery".into());
        }
        command(
            &overlay,
            &mut file,
            started,
            iteration,
            "final_hide",
            Overlay::hide_at_once,
        )?;
        log(&mut file, "{\"event\":\"drop_overlay_begin\"}")?;
        drop(overlay);
        log(&mut file, "{\"event\":\"drop_overlay_end\"}")?;
        drop(host);
        fs::write("result.json", format!("{{\"completed\":true,\"native_crash_observed\":false,\"pixel_behavior_checked\":false,\"renderer\":\"{}\",\"elapsed_ms\":{},\"iterations\":{iteration},\"wrapped_frames\":{wrapped},\"inline_frames\":{inline},\"mirror_frames\":{mirror},\"forced_device_recoveries\":{recoveries}}}\n", renderer.name(), started.elapsed().as_millis())).map_err(|e| e.to_string())?;
        println!(
            "SUMMARY: {iteration} iterations; no native crash observed. Pixel behavior was not checked."
        );
        Ok(())
    }
}
