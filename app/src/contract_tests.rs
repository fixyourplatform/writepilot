//! The samples of the window contract (`contract/`) against the dispatcher and the answer types: the C#
//! tests of `ui/WritePilot.UI.Tests` read the same files, so both sides agree on one form.
//!
//! - `contract/samples/<command>[.<variant>].json` = `{"args": {...}, "ok": <answer>}` or `{"args": {...}, "err": "<text>"}`:
//!   `args` parses into the argument struct of the dispatcher, `ok` into the answer type and back without loss;
//! - every command of [`COMMANDS`] has a sample and every sample names a command;
//! - `contract/events/<event>.json` = `{"payload": ...}`: the payload parses into the event's type and back.
use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use writepilot_core::firstrun::State as FlowState;
use writepilot_core::rewrite_view::{View, WindowKey};

use crate::commands::{self as c, COMMANDS};

pub fn dir(sub: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("contract").join(sub)
}

/// `(file name, parsed JSON)` of every `*.json` in `contract/<sub>`, sorted by name.
pub fn files(sub: &str) -> Vec<(String, Value)> {
    let mut out: Vec<(String, Value)> = std::fs::read_dir(dir(sub))
        .unwrap_or_else(|e| panic!("contract/{sub}: {e}"))
        .map(|entry| entry.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .map(|p| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(&p).unwrap();
            let value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("contract/{sub}/{name}: {e}"));
            (name, value)
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The value parses into `T` and serializes back to the same JSON: no field is lost, added or renamed.
fn same<T: DeserializeOwned + Serialize>(what: &str, v: &Value) {
    let t: T = serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("{what}: {e}"));
    assert_eq!(serde_json::to_value(&t).unwrap(), *v, "{what}: changed in the round trip");
}

fn none(what: &str, v: &Value) {
    assert_eq!(*v, json!({}), "{what}: the command takes no arguments");
}

fn parse<T: DeserializeOwned>(what: &str, v: &Value) {
    if let Err(e) = c::args::<T>(what, v.clone()) {
        panic!("{e}");
    }
}

/// `read_app_log` answers a JSON object built in place (`main.rs`).
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LogTail {
    text: String,
    truncated: bool,
}

/// The payload of `rewrite_key` (`rewrite_window.rs`: `{"session_id", "key"}`).
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RewriteKey {
    session_id: u64,
    key: WindowKey,
}

type Check = fn(&str, &Value);

/// The argument struct and the answer type of each command, as `commands::run` parses and answers it.
fn checks(cmd: &str) -> (Check, Check) {
    use crate::{SavedData, SettingsView, StatsView, Wizard};
    match cmd {
        "font_families" => (none, same::<Vec<String>>),
        "get_state" => (none, same::<FlowState>),
        "get_language" => (none, same::<String>),
        "get_wizard" => (none, same::<Wizard>),
        "choose_model" => (parse::<c::IdArgs>, same::<()>),
        "choose_recommended" | "dismiss_recommended" | "download_chosen" | "start_download" | "cancel_download"
        | "resume_download" | "finish_wizard" | "open_model_folder" | "open_typing_settings" | "check_update_now"
        | "apply_update_now" | "open_log_folder" | "open_download_page" | "rewrite_start_drag" => (none, same::<()>),
        "choose_file" => (parse::<c::PathArgs>, same::<Option<String>>),
        "set_screen_context" | "set_clipboard_context" => (parse::<c::OnArgs>, same::<()>),
        "turn_off_windows_suggestions" => (none, same::<bool>),
        "get_settings" | "reset_strip_place" | "reset_instructions" | "choose_local_rewrite" => (none, same::<SettingsView>),
        "system_status" => (none, same::<crate::system_integration::SystemStatus>),
        "set_launch_at_login" => (parse::<c::LaunchArgs>, same::<bool>),
        "app_icon" => (parse::<c::ExeArgs>, same::<Option<crate::app_icons::IconPixels>>),
        "update_settings" => (parse::<c::PatchArgs>, same::<SettingsView>),
        "add_app_rule" => (parse::<c::InputArgs>, same::<SettingsView>),
        "pick_app_rule" => (parse::<c::PathArgs>, same::<Option<SettingsView>>),
        "remove_app_rule" => (parse::<c::KeyArgs>, same::<SettingsView>),
        "choose_cloud_rewrite" => (parse::<c::ChoiceArgs>, same::<SettingsView>),
        "get_saved_data" => (none, same::<SavedData>),
        "delete_saved" => (parse::<c::ScopeArgs>, same::<SavedData>),
        "get_statistics" => (parse::<c::DaysArgs>, same::<StatsView>),
        "get_diagnostics" => (none, same::<crate::runtime_link::Diagnostics>),
        "get_telemetry_status" => (none, same::<writepilot_core::telemetry::Status>),
        "get_update" => (none, same::<crate::updater::UpdateView>),
        "get_log_path" => (none, same::<String>),
        "read_app_log" => (none, same::<LogTail>),
        "take_open_app" => (none, same::<Option<String>>),
        "rewrite_ready" => (parse::<c::ReadyArgs>, same::<View>),
        "rewrite_resize" => (parse::<c::ResizeArgs>, same::<()>),
        "rewrite_action" => (parse::<c::ActionArgs>, same::<()>),
        "rewrite_spelling_word" => (parse::<c::SpellingArgs>, same::<crate::rewrite_window::SpellingWord>),
        "rewrite_edit" => (parse::<c::EditArgs>, same::<crate::rewrite_window::Submission>),
        "rewrite_accept" | "rewrite_cancel" | "rewrite_take_focus" | "rewrite_copy" => (parse::<c::OperationArgs>, same::<()>),
        "rewrite_return_focus" => (parse::<c::ReturnFocusArgs>, same::<()>),
        _ => panic!("{cmd}: no check for this command"),
    }
}

#[test]
fn every_command_has_a_sample_and_every_sample_a_command() {
    let named: BTreeSet<String> = files("samples").iter().map(|(name, _)| name.split('.').next().unwrap().to_string()).collect();
    let commands: BTreeSet<String> = COMMANDS.iter().map(|c| c.to_string()).collect();
    let missing: Vec<_> = commands.difference(&named).collect();
    let extra: Vec<_> = named.difference(&commands).collect();
    assert!(missing.is_empty(), "commands without a sample: {missing:?}");
    assert!(extra.is_empty(), "samples of no command: {extra:?}");
}

#[test]
fn command_samples_parse_into_the_arguments_and_answers_of_the_dispatcher() {
    let samples = files("samples");
    assert!(samples.len() >= COMMANDS.len(), "{} samples", samples.len());
    for (name, sample) in &samples {
        let cmd = name.split('.').next().unwrap();
        let (args, answer) = checks(cmd);
        let obj = sample.as_object().unwrap_or_else(|| panic!("{name}: not an object"));
        let keys: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
        args(name, obj.get("args").unwrap_or_else(|| panic!("{name}: no args")));
        if let Some(ok) = obj.get("ok") {
            assert_eq!(keys, BTreeSet::from(["args", "ok"]), "{name}");
            answer(name, ok);
        } else {
            assert_eq!(keys, BTreeSet::from(["args", "err"]), "{name}");
            assert!(obj["err"].as_str().is_some_and(|e| !e.is_empty()), "{name}: err is not a text");
        }
    }
}

#[test]
fn event_samples_parse_into_the_event_types() {
    let events = files("events");
    let names: Vec<&str> = events.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["open_app.json", "rewrite.json", "rewrite_key.json", "state.json", "update.json"]);
    for (name, sample) in &events {
        let obj = sample.as_object().unwrap();
        assert_eq!(obj.keys().collect::<Vec<_>>(), ["payload"], "{name}");
        let payload = &obj["payload"];
        match name.as_str() {
            "state.json" => same::<FlowState>(name, payload),
            "open_app.json" => same::<String>(name, payload),
            "update.json" => same::<crate::updater::UpdateView>(name, payload),
            "rewrite.json" => same::<View>(name, payload),
            _ => same::<RewriteKey>(name, payload),
        }
    }
}
