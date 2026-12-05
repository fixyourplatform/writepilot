//! Read-only context counts of the Codex composer; runs only on an interactive desktop prepared for the test.
//! Required: --pid <ChatGPT.exe PID> --desktop-test 1.
//! Does not activate/focus windows, type, use clipboard, engine or store. The
//! parent verifies/focuses the empty composer before launching this bounded probe.

#[cfg(not(windows))]
fn main() {
    eprintln!("placeholder_context requires an interactive Windows desktop");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    if !native::run() { std::process::exit(1); }
}

#[cfg(windows)]
mod native {
    use std::{sync::mpsc, time::{Duration, Instant}};
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    use writepilot_field::{FieldEvent, FieldReader, Reading};

    fn failure(reason: &str) -> bool {
        println!("{{\"passed\":false,\"reason\":\"{reason}\"}}");
        false
    }

    fn foreground(expected: u32) -> Option<isize> {
        let window = unsafe { GetForegroundWindow() };
        let mut pid = 0;
        let thread = unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
        (!window.0.is_null() && thread != 0 && pid == expected).then_some(window.0 as isize)
    }

    fn report(reading: &Reading, barriers: usize, passed: bool) -> bool {
        let g = &reading.geometry;
        println!(concat!("{{\"passed\":{},\"readable\":{},\"before_utf16\":{},\"after_utf16\":{},",
            "\"has_selection\":{},\"focus_barriers\":{},\"geometry_counts\":{{",
            "\"caret\":{},\"element\":{},\"line\":{},\"line_before\":{}}}}}"),
            passed, reading.field.readable, reading.field.before.encode_utf16().count(),
            reading.field.after.encode_utf16().count(), reading.field.has_selection, barriers,
            u8::from(g.caret.is_some()), u8::from(g.element.is_some()),
            u8::from(g.line.is_some()), u8::from(g.line_before.is_some()));
        passed
    }

    pub fn run() -> bool {
        let args: Vec<_> = std::env::args().skip(1).collect();
        if args.len() != 4 || args[0] != "--pid" || args[2] != "--desktop-test" || args[3] != "1" {
            return failure("explicit_desktop_scope_required");
        }
        let Some(pid) = args[1].parse::<u32>().ok().filter(|pid| *pid != 0) else {
            return failure("invalid_process_scope");
        };
        let Some(window) = foreground(pid) else { return failure("foreground_scope_mismatch"); };
        let (reader, events) = FieldReader::start_with_events();
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut next_read = Instant::now();
        let mut barriers = 0;
        let mut last = None;
        while Instant::now() < deadline {
            if foreground(pid) != Some(window) { return failure("foreground_scope_changed"); }
            if Instant::now() >= next_read {
                reader.read_now();
                next_read = Instant::now() + Duration::from_millis(150);
            }
            match events.recv_timeout(Duration::from_millis(25)) {
                Ok(FieldEvent::FocusChanged { .. }) => barriers += 1,
                Ok(FieldEvent::Reading(reading)) => {
                    if foreground(pid) != Some(window) { return failure("foreground_scope_changed"); }
                    if reading.target.pid != pid || reading.target.foreground != window
                        || !reading.field.app.eq_ignore_ascii_case("ChatGPT.exe")
                        || !reading.field.class_name.split_whitespace().any(|part| part == "ProseMirror")
                    { return failure("focused_composer_scope_mismatch"); }
                    if reading.field.readable { return report(&reading, barriers, true); }
                    last = Some(reading);
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return failure("field_reader_disconnected"),
                _ => {}
            }
        }
        match last { Some(reading) => report(&reading, barriers, false), None => failure("field_reading_unavailable") }
    }
}
