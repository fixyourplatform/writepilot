//! The commands of the window process: one dispatcher from the command name and its JSON arguments to
//! the handlers in `main.rs` and `rewrite_window.rs`, plugged into [`crate::ipc::Server`].
//!
//! Names and argument keys are those of the former web window's `invoke` calls: its host turned the names of Rust arguments into
//! camelCase (`expected_session_id` → `expectedSessionId`), nested objects kept their own keys (`choice.key_file`).
//! A missing optional argument is `None`, as before. The answer is the value the former command returned (`()` is
//! `null`); an error is the text of its `Err`.
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use writepilot_core::rewrite::Action;
use writepilot_core::rules::RuleKey;
use writepilot_core::spelling;

use crate::host::App;
use crate::{CloudChoice, rewrite_window as rw};

/// Every command the window process may call (`pick_key_file` is gone: the window chooses the path).
pub const COMMANDS: [&str; 54] = [
    "font_families", "get_state", "get_language", "get_wizard", "choose_model", "choose_recommended", "dismiss_recommended",
    "download_chosen", "start_download", "choose_file", "cancel_download", "resume_download", "set_screen_context",
    "set_clipboard_context", "turn_off_windows_suggestions", "finish_wizard", "get_settings", "system_status",
    "set_launch_at_login", "open_model_folder", "open_typing_settings", "app_icon", "update_settings", "reset_strip_place",
    "add_app_rule", "pick_app_rule", "remove_app_rule", "reset_instructions", "choose_cloud_rewrite", "choose_local_rewrite",
    "get_saved_data", "delete_saved", "get_statistics", "get_diagnostics", "get_telemetry_status", "get_update",
    "check_update_now", "apply_update_now", "get_log_path", "read_app_log", "open_log_folder", "open_download_page",
    "take_open_app", "rewrite_ready", "rewrite_resize", "rewrite_action", "rewrite_spelling_word", "rewrite_edit",
    "rewrite_accept", "rewrite_cancel", "rewrite_take_focus", "rewrite_return_focus", "rewrite_copy", "rewrite_start_drag",
];

#[derive(Deserialize)]
pub struct IdArgs {
    pub id: String,
}

#[derive(Deserialize)]
pub struct PathArgs {
    pub path: String,
}

#[derive(Deserialize)]
pub struct OnArgs {
    pub on: bool,
}

#[derive(Deserialize)]
pub struct LaunchArgs {
    pub enabled: bool,
    /// The user pressed «Use this copy»: point another copy's entry at this executable.
    #[serde(default)]
    pub replace_other: bool,
}

#[derive(Deserialize)]
pub struct ExeArgs {
    pub exe: String,
}

#[derive(Deserialize)]
pub struct PatchArgs {
    pub patch: serde_json::Map<String, Value>,
}

#[derive(Deserialize)]
pub struct InputArgs {
    pub input: String,
}

#[derive(Deserialize)]
pub struct KeyArgs {
    pub key: RuleKey,
}

#[derive(Deserialize)]
pub struct ChoiceArgs {
    pub choice: CloudChoice,
}

#[derive(Deserialize)]
pub struct ScopeArgs {
    pub scope: Option<String>,
}

#[derive(Deserialize)]
pub struct DaysArgs {
    pub days: u32,
}

/// `rewrite_ready`: the window of the window process the Rewrite is drawn in.
#[derive(Deserialize)]
pub struct ReadyArgs {
    pub hwnd: i64,
}

#[derive(Deserialize)]
pub struct ResizeArgs {
    pub height: f64,
    pub seq: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationArgs {
    pub expected_session_id: u64,
    pub expected_revision: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionArgs {
    pub action: Action,
    pub expected_session_id: u64,
    pub expected_revision: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpellingArgs {
    pub expected_session_id: u64,
    pub expected_revision: u64,
    pub included: Option<bool>,
    pub language: Option<spelling::Language>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditArgs {
    pub instruction: String,
    pub expected_session_id: u64,
    pub expected_revision: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReturnFocusArgs {
    pub to_source: bool,
    pub expected_session_id: u64,
    pub expected_revision: u64,
}

pub fn args<T: DeserializeOwned>(cmd: &str, value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|e| format!("invalid arguments of {cmd}: {e}"))
}

fn ok(value: impl Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

/// Runs one command on the calling thread (each pipe call has its own), with COM ready for the shell calls that ran
/// on the former host's main thread before (`ShellExecuteW`, icons).
pub fn dispatch(app: &App, cmd: &str, a: Value) -> Result<Value, String> {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    // SAFETY: paired with CoUninitialize below on the same thread when it succeeded.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let result = run(app, cmd, a);
    if com {
        // SAFETY: the CoInitializeEx above succeeded on this thread.
        unsafe { CoUninitialize() };
    }
    result
}

fn run(app: &App, cmd: &str, a: Value) -> Result<Value, String> {
    if !COMMANDS.contains(&cmd) {
        return Err(format!("unknown command {cmd}"));
    }
    let s = &app.shared().ok_or("WritePilot is still starting")?;
    match cmd {
        "font_families" => ok(crate::font_families()),
        "get_state" => ok(crate::get_state(s)),
        "get_language" => ok(crate::get_language(s)),
        "get_wizard" => ok(crate::get_wizard(s)),
        "choose_model" => ok(crate::choose_model(args::<IdArgs>(cmd, a)?.id, s)?),
        "choose_recommended" => ok(crate::choose_recommended(s)?),
        "dismiss_recommended" => ok(crate::dismiss_recommended(s)?),
        "download_chosen" => ok(crate::download_chosen(s)?),
        "start_download" => ok(crate::start_download(s)?),
        "choose_file" => ok(crate::choose_file(args::<PathArgs>(cmd, a)?.path, s)?),
        "cancel_download" => ok(crate::cancel_download(s)),
        "resume_download" => ok(crate::resume_download(s)),
        "set_screen_context" => ok(crate::set_screen_context(args::<OnArgs>(cmd, a)?.on, s)?),
        "set_clipboard_context" => ok(crate::set_clipboard_context(args::<OnArgs>(cmd, a)?.on, s)?),
        "turn_off_windows_suggestions" => ok(crate::turn_off_windows_suggestions(app)?),
        "finish_wizard" => ok(crate::finish_wizard(s)?),
        "get_settings" => ok(crate::get_settings(s)),
        "system_status" => ok(crate::system_status()),
        "set_launch_at_login" => {
            let l = args::<LaunchArgs>(cmd, a)?;
            ok(crate::set_launch_at_login(l.enabled, l.replace_other)?)
        },
        "open_model_folder" => ok(crate::open_model_folder(app)?),
        "open_typing_settings" => ok(crate::open_typing_settings()?),
        "app_icon" => ok(crate::app_icon(args::<ExeArgs>(cmd, a)?.exe)?),
        "update_settings" => ok(crate::update_settings(args::<PatchArgs>(cmd, a)?.patch, app, s)?),
        "reset_strip_place" => ok(crate::reset_strip_place(s)?),
        "add_app_rule" => ok(crate::add_app_rule(args::<InputArgs>(cmd, a)?.input, s)?),
        "pick_app_rule" => ok(crate::pick_app_rule(args::<PathArgs>(cmd, a)?.path, s)?),
        "remove_app_rule" => ok(crate::remove_app_rule(args::<KeyArgs>(cmd, a)?.key, s)?),
        "reset_instructions" => ok(crate::reset_instructions(s)?),
        "choose_cloud_rewrite" => ok(crate::choose_cloud_rewrite(args::<ChoiceArgs>(cmd, a)?.choice, s)?),
        "choose_local_rewrite" => ok(crate::choose_local_rewrite(s)?),
        "get_saved_data" => ok(crate::get_saved_data(s)?),
        "delete_saved" => ok(crate::delete_saved(args::<ScopeArgs>(cmd, a)?.scope, s)?),
        "get_statistics" => ok(crate::get_statistics(args::<DaysArgs>(cmd, a)?.days, s)?),
        "get_diagnostics" => ok(crate::get_diagnostics(s)),
        "get_telemetry_status" => ok(crate::get_telemetry_status()),
        "get_update" => ok(crate::get_update(s)),
        "check_update_now" => ok(crate::check_update_now(s)),
        "apply_update_now" => ok(crate::apply_update_now(app, s)),
        "get_log_path" => ok(crate::get_log_path(app)?),
        "read_app_log" => ok(crate::read_app_log(app)?),
        "open_log_folder" => ok(crate::open_log_folder(app)?),
        "open_download_page" => ok(crate::open_download_page()?),
        "take_open_app" => ok(crate::take_open_app(s)),
        "rewrite_ready" => ok(rw::rewrite_ready(args::<ReadyArgs>(cmd, a)?.hwnd, app)?),
        "rewrite_resize" => {
            let x: ResizeArgs = args(cmd, a)?;
            ok(rw::rewrite_resize(x.height, x.seq, app))
        }
        "rewrite_action" => {
            let x: ActionArgs = args(cmd, a)?;
            ok(rw::rewrite_action(x.action, x.expected_session_id, x.expected_revision, app)?)
        }
        "rewrite_spelling_word" => {
            let x: SpellingArgs = args(cmd, a)?;
            ok(rw::rewrite_spelling_word(x.expected_session_id, x.expected_revision, x.included, x.language, app)?)
        }
        "rewrite_edit" => {
            let x: EditArgs = args(cmd, a)?;
            ok(rw::rewrite_edit(x.instruction, x.expected_session_id, x.expected_revision, app)?)
        }
        "rewrite_accept" => {
            let x: OperationArgs = args(cmd, a)?;
            ok(rw::rewrite_accept(x.expected_session_id, x.expected_revision, app)?)
        }
        "rewrite_cancel" => {
            let x: OperationArgs = args(cmd, a)?;
            ok(rw::rewrite_cancel(x.expected_session_id, x.expected_revision, app)?)
        }
        "rewrite_take_focus" => {
            let x: OperationArgs = args(cmd, a)?;
            ok(rw::rewrite_take_focus(x.expected_session_id, x.expected_revision, app)?)
        }
        "rewrite_return_focus" => {
            let x: ReturnFocusArgs = args(cmd, a)?;
            ok(rw::rewrite_return_focus(x.to_source, x.expected_session_id, x.expected_revision, app)?)
        }
        "rewrite_copy" => {
            let x: OperationArgs = args(cmd, a)?;
            ok(rw::rewrite_copy(x.expected_session_id, x.expected_revision, app)?)
        }
        "rewrite_start_drag" => ok(rw::rewrite_start_drag(app)?),
        _ => Err(format!("unknown command {cmd}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;

    fn app() -> App {
        let dir = std::env::temp_dir().join(format!("wp-commands-{}", std::process::id()));
        App::new(dir.clone(), dir.join("data"), dir.join("local"))
    }

    #[test]
    fn an_unknown_command_is_an_error_and_a_known_one_waits_for_the_start() {
        let app = app();
        assert_eq!(dispatch(&app, "no_such_command", json!({})), Err("unknown command no_such_command".into()));
        assert_eq!(dispatch(&app, "pick_key_file", json!({})), Err("unknown command pick_key_file".into()));
        assert_eq!(dispatch(&app, "get_state", json!({})), Err("WritePilot is still starting".into()));
    }

    #[test]
    fn camel_case_keys_of_the_former_invoke_calls_are_parsed() {
        let x: ReturnFocusArgs = args("rewrite_return_focus", json!({"toSource": true, "expectedSessionId": 7, "expectedRevision": 9})).unwrap();
        assert!(x.to_source);
        assert_eq!((x.expected_session_id, x.expected_revision), (7, 9));
        let x: SpellingArgs = args("rewrite_spelling_word", json!({"expectedSessionId": 1, "expectedRevision": 2})).unwrap();
        assert_eq!((x.included, x.language.is_none()), (None, true));
        let x: ActionArgs = args("rewrite_action", json!({"action": {"kind": "shorter"}, "expectedSessionId": 3, "expectedRevision": 4})).unwrap();
        assert_eq!(x.expected_revision, 4);
        let x: ChoiceArgs = args("choose_cloud_rewrite", json!({"choice": {"provider": "openai", "address": "", "model": "m", "key_file": "C:\\k.txt"}})).unwrap();
        assert_eq!(PathBuf::from(&x.choice.key_file), PathBuf::from("C:\\k.txt"));
        let x: ScopeArgs = args("delete_saved", json!({})).unwrap();
        assert_eq!(x.scope, None);
        // the Rust names are not what the window sends
        assert!(args::<OperationArgs>("rewrite_copy", json!({"expected_session_id": 1, "expected_revision": 2})).is_err());
        let e = args::<DaysArgs>("get_statistics", json!({"days": "seven"})).err().unwrap();
        assert!(e.starts_with("invalid arguments of get_statistics"), "{e}");
    }
}
