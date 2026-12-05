//! Local, bounded trace of the reported Notepad tab-switch issue.
use serde_json::{Value, json};
use std::{
    hash::{BuildHasher, RandomState},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use writepilot_runtime::{HintTrace, Reading, Target};

pub struct Trace {
    path: Option<PathBuf>,
    ids: RandomState,
}

impl Trace {
    pub fn new(directory: Option<PathBuf>) -> Self {
        Self {
            path: directory.map(|d| d.join("notepad-hints.jsonl")),
            ids: RandomState::new(),
        }
    }

    pub fn record(&self, r: &Reading, stage: HintTrace, ticket: Option<u64>) {
        if !r.field.app.eq_ignore_ascii_case("notepad.exe") || r.field.password {
            return;
        }
        let mut detail = match stage {
            HintTrace::Read {
                source_changed,
                context_changed,
                after_input,
                silence,
                held,
            } => json!({
                "stage":"read", "source_changed":source_changed, "after_input":after_input,"context_changed":context_changed,
                "silence":silence.map(|s| format!("{s:?}")), "held":held,
                "unreadable":r.unreadable_reason().map(|s| format!("{s:?}")),
            }),
            HintTrace::Request => json!({"stage":"request"}),
            HintTrace::FocusLeft => json!({"stage":"focus_left"}),
            HintTrace::Hidden(why) => json!({"stage":"hide","reason":format!("{why:?}")}),
            HintTrace::Cancel => json!({"stage":"cancel"}),
            HintTrace::Reply { shows, ended } => {
                json!({"stage":"reply","show_requested":shows,"ended":ended})
            }
            HintTrace::Park { entry } => json!({"stage":"park","entry":entry}),
            HintTrace::Restore { entry } => json!({"stage":"restore","entry":entry}),
            HintTrace::Submitted { generation } => {
                json!({"stage":"submit","generation":generation})
            }
            HintTrace::Skipped(reason) => json!({"stage":"skip","reason":reason}),
        };
        let t = &r.target;
        detail["field_id"] = json!(self.ids.hash_one((
            t.foreground,
            t.focus,
            t.pid,
            t.element,
            &t.element_id,
            r.field.element
        )));
        detail["read_seq"] = json!(r.seq);
        detail["ticket"] = json!(ticket);
        detail["reader_level"] = json!(format!("{:?}", r.level));
        detail["caret"] =
            json!(
                r.geometry
                    .caret
                    .map(|c| [c.left, c.top, c.right - c.left, c.bottom - c.top])
            );
        detail["at_line_start"] = json!(r.field.readable.then(|| {
            r.field.before.is_empty()
                || r.field
                    .before
                    .ends_with(['\n', '\r', '\u{2028}', '\u{2029}'])
        }));
        detail["line_step"] = json!(r.geometry.line_step);
        if matches!(stage, HintTrace::Read { .. } | HintTrace::Submitted { .. }) {
            detail["gui_caret"] = json!(gui_caret(t));
        }
        self.write(detail);
    }

    pub fn write(&self, mut detail: Value) {
        let Some(path) = &self.path else { return };
        detail["session"] = json!(self.ids.hash_one("session"));
        detail["unix_ms"] = json!(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64
        );
        let _ = crate::journal::append_bounded(path, &detail, 4 * 1024 * 1024);
    }
}

// Independent native observation, in screen pixels. A different focused window supplies no evidence.
fn gui_caret(target: &Target) -> Option<[i32; 4]> {
    use windows::Win32::{
        Foundation::{HWND, POINT},
        Graphics::Gdi::ClientToScreen,
        UI::WindowsAndMessaging::{
            GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId,
        },
    };
    let foreground = HWND(target.foreground as _);
    let mut gui = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        if foreground.0.is_null() || GetForegroundWindow() != foreground {
            return None;
        }
        let tid = GetWindowThreadProcessId(foreground, None);
        if tid == 0
            || GetGUIThreadInfo(tid, &mut gui).is_err()
            || gui.hwndFocus.0 as isize != target.focus
            || gui.hwndCaret.0.is_null()
            || gui.hwndFocus != gui.hwndCaret
        {
            return None;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(gui.hwndCaret, Some(&mut pid));
        if pid != target.pid {
            return None;
        }
        let r = gui.rcCaret;
        let mut p = POINT {
            x: r.left,
            y: r.top,
        };
        if !ClientToScreen(gui.hwndCaret, &mut p).as_bool() {
            return None;
        }
        Some([p.x, p.y, r.right - r.left, r.bottom - r.top])
    }
}
