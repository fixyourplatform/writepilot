//! Scoped synthetic-fixture recorder, never a general desktop recording command.
//! Windows: --pid N --window HWND --rect x,y,w,h --desktop-test 1
//! --synthetic-fixture 1 --output NEW_ABSOLUTE_LOCAL_DIR [--duration-ms 3000]
//! [--budget-mib 256]. Caller must clear the field and arrange synthetic content
//! before starting this process, then keep it synthetic until this process exits.
//! A PID/HWND and the two attestations cannot prove that pixels are private.
//! Desktop Duplication reports desktop updates, not every application's render.
//! This tool does not composite a separately reported hardware mouse pointer.
//! Wait for stdout READY (first cropped baseline) before sending synthetic input.
//! Scope checks bracket GPU/CPU capture; they cannot detect transient focus changes
//! between polls, occlusion, or field reflow within an unchanged client rectangle.
//! Isolated fixture setup remains the caller's responsibility. GPU Map can block;
//! duration is an acquisition-loop limit, not a hard driver-call timeout.
//! Exit 0: bounded run saved without reported loss; 3: partial/empty/dropped run;
//! 2: refusal/setup or persistence failure. complete_coverage is always false.

#[cfg(any(windows, test))]
#[path = "frame_sequence/contracts.rs"]
mod contracts;

#[cfg(windows)]
#[path = "frame_sequence/capture.rs"]
mod capture;

#[cfg(windows)]
fn main() {
    let result = contracts::Config::parse(std::env::args().skip(1)).and_then(capture::run);
    match result {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("frame_sequence: {error}");
            std::process::exit(2);
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("frame_sequence requires Windows; no capture performed.");
    std::process::exit(2);
}
