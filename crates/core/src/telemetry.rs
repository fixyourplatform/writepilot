//! Technical reports only: a closed schema, independent of the local diagnostic log.
//! Unknown fields and free-form strings never cross this boundary.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

mod recorder;
pub use recorder::{Recorder, Reports, Status};

pub const ENDPOINT: &str = "https://goldenllama.lol/writepilot/diagnostics/v1/reports";
pub const MAX_BYTES: usize = 64 * 1024;
pub const MAX_EVENTS: usize = 128;
const EVENTS: &[&str] = &[
    "start",
    "runtime",
    "first_run",
    "hint_geometry",
    "suggestion_window",
    "hide_from_capture",
    "window_error",
    "start_error",
    "settings_broken",
    "update_check",
    "update_download",
    "update_ready",
    "update_apply",
    "update_done",
    "update_error",
    "update_manifest_rejected",
    "update_package_rejected",
    "update_rollback",
    "update_recovery",
    "process_exit",
    "previous_unclean",
];
const NUMBERS: &[&str] = &[
    "acceptance_context_bits",
    "latency_ms",
    "shown_ms",
    "dpi",
    "percent",
    "chars",
    "line_step",
    "baseline_y",
    "exception_code",
    "error_code",
];
const FLAGS: &[&str] = &[
    "replay_requested",
    "first_suggestion",
    "reading_held",
    "suggestion_replaced",
    "caret_known",
    "field_known",
    "portable",
    "font_guessed",
    "backdrop_available",
];
const LABELS: &[(&str, &[&str])] = &[
    ("acceptance_cancel_reason", &["shutdown", "settings_changed", "key_passed", "focus_changed",
        "reading_target_changed", "reading_context_changed", "window_moving",
        "result_target_changed", "result_cancelled", "deadline_expired"]),
    (
        "engine",
        &["starting", "ready", "restarting", "stopped", "unavailable"],
    ),
    (
        "hook",
        &["installed", "reinstalled", "unavailable", "stopped"],
    ),
    // writepilot_hook::HookNotice::code; core does not depend on hook, the runtime and app tests keep both in step
    (
        "hook_notice",
        &[
            "accept_key_expired",
            "delayed_replay_rejected",
            "barrier_overflow",
            "recovery_click_failed",
            "sibling_actions_suppressed",
            "barrier_field_changed",
            "barrier_replay_rejected",
            "barrier_batch_incomplete",
            "barrier_input_stale",
            "delayed_key_target_changed",
            "barrier_key_target_changed",
        ],
    ),
    // writepilot_hook::BarrierState::code; core does not depend on hook, the runtime and app tests keep both in step
    ("input_barrier", &["cleanup_unconfirmed", "clear"]),
    (
        "rewrite",
        &[
            "started",
            "restarted",
            "done",
            "failed",
            "replaced",
            "refused",
            "cancelled",
        ],
    ),
    // keys::RewritePass::code: why the Rewrite key went to the application
    ("rewrite_passed", &["focus_may_move", "no_field", "unreadable", "composing", "password", "elevated",
        "app_excluded", "terminal", "selection_unknown", "selection_not_restorable", "not_replaceable",
        "nothing_to_rewrite", "recheck_unavailable"]),
    ("drawn", &["line", "wrapped", "panel"]),
    ("renderer", &["dcomp", "layered"]),
    ("accelerator", &["cpu", "cuda", "vulkan"]),
    ("level", &["uia", "msaa", "gui_thread_info", "none"]),
];

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// A new session/report identifier, unrelated to a machine or account. No persistent tracking ID.
pub fn identifier() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let entropy = format!(
        "{:?}:{}:{}",
        SystemTime::now(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    format!("{:x}", Sha256::digest(entropy.as_bytes()))[..32].to_string()
}

pub fn release_version(version: &str) -> bool {
    // Only a compiled release identifier may be included, never a file path/model name: X.Y.Z, or the
    // X.Y.Z-YYYYMMDD-<commit> of earlier releases.
    regex::Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+(-[0-9]{8}-[0-9a-f]{7,40})?$")
        .unwrap()
        .is_match(version)
        && version.len() <= 80
}

pub fn event(line: &Value) -> Option<Value> {
    let name = line.get("event")?.as_str()?;
    if !EVENTS.contains(&name) {
        return None;
    }
    let mut clean = Map::new();
    clean.insert("event".into(), json!(name));
    clean.insert(
        "unix_ms".into(),
        json!(
            line.get("unix_ms")
                .and_then(Value::as_u64)
                .filter(|v| *v <= 9_007_199_254_740_991)
                .unwrap_or_else(now_ms)
        ),
    );
    for key in NUMBERS {
        if let Some(v) = line.get(*key).filter(|v| {
            if *key == "acceptance_context_bits" {
                return v.as_u64().is_some_and(|bits| bits <= 63);
            }
            v.as_f64()
                .is_some_and(|n| n.is_finite() && n.abs() <= i32::MAX as f64)
        }) {
            clean.insert((*key).into(), v.clone());
        }
    }
    for key in FLAGS {
        if let Some(v) = line.get(*key).and_then(Value::as_bool) {
            clean.insert((*key).into(), json!(v));
        }
    }
    for (key, allowed) in LABELS {
        // The local log writes the accelerator as `Accelerator` serializes (`Cuda`, as on the diagnostics screen); the
        // report's dictionary has it in lower case.
        let label = line.get(*key).and_then(Value::as_str).map(|v| {
            if *key == "accelerator" { v.to_ascii_lowercase() } else { v.to_string() }
        });
        if let Some(v) = label.filter(|v| allowed.contains(&v.as_str())) {
            clean.insert((*key).into(), json!(v));
        }
    }
    Some(Value::Object(clean))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub schema: u8,
    pub report_id: String,
    pub session_id: String,
    pub version: String,
    pub started_ms: u64,
    pub observed_ms: u64,
    pub previous_unclean: bool,
    pub clean_exit: bool,
    pub events: Vec<Value>,
}

impl Report {
    pub fn new(version: &str) -> Self {
        let now = now_ms();
        Self {
            schema: 1,
            report_id: identifier(),
            session_id: identifier(),
            version: version.into(),
            started_ms: now,
            observed_ms: now,
            previous_unclean: false,
            clean_exit: false,
            events: Vec::new(),
        }
    }

    pub fn push(&mut self, line: &Value) {
        if let Some(clean) = event(line) {
            self.observed_ms = now_ms();
            self.report_id = identifier();
            if self.events.len() == MAX_EVENTS {
                self.events.remove(0);
            }
            self.events.push(clean);
        }
    }

    /// Re-check persisted reports before sending: local files are not trusted input.
    pub fn bytes(&self) -> Option<Vec<u8>> {
        let id = |s: &str| {
            s.len() == 32
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        if self.schema != 1
            || !id(&self.report_id)
            || !id(&self.session_id)
            || !release_version(&self.version)
            || self.events.len() > MAX_EVENTS
            || self.started_ms > 9_007_199_254_740_991
            || self.observed_ms > 9_007_199_254_740_991
            || self.events.iter().any(|v| event(v).as_ref() != Some(v))
        {
            return None;
        }
        serde_json::to_vec(self)
            .ok()
            .filter(|b| b.len() <= MAX_BYTES)
    }

    pub fn load(path: &std::path::Path) -> Option<Self> {
        use std::io::Read;
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take((MAX_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > MAX_BYTES {
            return None;
        }
        let report: Self = serde_json::from_slice(&bytes).ok()?;
        report.bytes()?;
        Some(report)
    }

    pub fn save(&self, path: &std::path::Path) -> std::io::Result<()> {
        use std::io::Write;
        let bytes = self
            .bytes()
            .ok_or_else(|| std::io::Error::other("invalid technical report"))?;
        let temporary = path.with_extension("tmp");
        let mut f = std::fs::File::create(&temporary)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(temporary, path)
    }
}

/// No redirects and a short overall deadline: the receiver cannot redirect diagnostics elsewhere.
pub fn send(report: &Report) -> bool {
    let Some(bytes) = report.bytes() else {
        return false;
    };
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .build()
        .into();
    agent
        .post(ENDPOINT)
        .header("Content-Type", "application/json")
        .header("User-Agent", "WritePilot-diagnostics/1")
        .send(bytes.as_slice())
        .is_ok_and(|response| response.status().as_u16() == 204)
}

#[cfg(test)]
mod tests {
    use super::*;
    const VERSION: &str = "0.1.0-20261115-abcdef0";

    #[test]
    fn arbitrary_text_and_private_context_do_not_cross_the_report_boundary() {
        let raw = json!({"event":"runtime", "unix_ms":12, "rewrite":"failed", "engine":"SECRET",
            "reason":"my private text", "error":"token secret", "path":"C:/Users/Name", "app":"private.exe",
            "domain":"private.example", "text":"my clipboard", "profile":"About you", "chars":17});
        assert_eq!(
            event(&raw),
            Some(json!({"event":"runtime","unix_ms":12,"rewrite":"failed","chars":17}))
        );
        assert!(event(&json!({"event":"private text"})).is_none());
        assert!(
            event(&json!({"event":"hint_geometry","font":{"name":"secret"}}))
                .unwrap()
                .get("font")
                .is_none()
        );
    }

    #[test]
    fn release_version_is_a_plain_number_or_the_earlier_dated_name() {
        for ok in ["1.0.0", "1.0.17", "12.3.456", "0.1.0-20261202-bb962ca"] {
            assert!(release_version(ok), "{ok}");
        }
        for bad in ["", "1.0", "1.0.1-dev", "v1.0.1", "1.0.1-20261202", "development", "C:/Users/Name/model.gguf"] {
            assert!(!release_version(bad), "{bad}");
        }
    }

    #[test]
    fn the_accelerator_of_the_log_reaches_the_report_in_the_dictionary_case() {
        let first_run = json!({"event":"first_run", "unix_ms":12, "stage":"ready", "accelerator":"Cuda"});
        assert_eq!(event(&first_run), Some(json!({"event":"first_run","unix_ms":12,"accelerator":"cuda"})));
        let runtime = json!({"event":"runtime", "unix_ms":12, "engine":"ready", "accelerator":"Vulkan", "generation":1, "pid":4242});
        assert_eq!(event(&runtime), Some(json!({"event":"runtime","unix_ms":12,"engine":"ready","accelerator":"vulkan"})));
        assert_eq!(event(&json!({"event":"runtime","unix_ms":12,"accelerator":"Cpu"})).unwrap()["accelerator"], "cpu");
        for unknown in [json!("Metal"), json!("CUDA0"), json!(""), json!(1)] {
            let line = json!({"event":"runtime", "unix_ms":12, "accelerator":unknown});
            assert!(event(&line).unwrap().get("accelerator").is_none(), "{line}");
        }
        // other labels stay case-exact
        assert!(event(&json!({"event":"runtime","unix_ms":12,"engine":"Ready"})).unwrap().get("engine").is_none());
    }

    #[test]
    fn acceptance_cancellation_keeps_only_closed_reason_and_bounded_context_bits() {
        let raw = json!({"event":"runtime", "unix_ms":12,
            "acceptance_cancel_reason":"reading_context_changed", "acceptance_context_bits":33,
            "replay_requested":true, "reason":"PRIVATE TEXT", "before":"PRIVATE TEXT"});
        assert_eq!(event(&raw), Some(json!({"event":"runtime", "unix_ms":12,
            "acceptance_cancel_reason":"reading_context_changed", "acceptance_context_bits":33,
            "replay_requested":true})));
        for value in [json!(64), json!(-1), json!(1.5), json!("PRIVATE TEXT"), json!(true)] {
            let mut invalid = raw.clone();
            invalid["acceptance_context_bits"] = value;
            assert!(event(&invalid).unwrap().get("acceptance_context_bits").is_none());
        }
        let mut invalid = raw;
        invalid["acceptance_cancel_reason"] = json!("PRIVATE TEXT");
        assert!(event(&invalid).unwrap().get("acceptance_cancel_reason").is_none());
    }

    #[test]
    fn untrusted_queue_is_rejected_instead_of_being_sent() {
        let mut report = Report::new(VERSION);
        report.push(&json!({"event":"start"}));
        assert!(report.bytes().is_some());
        report.events[0]["secret"] = json!("a password");
        assert!(report.bytes().is_none());
        report.events.clear();
        report.version = "user supplied model path".into();
        assert!(report.bytes().is_none());
    }

    #[test]
    fn report_retains_a_bounded_recent_history_and_retry_identity() {
        let mut report = Report::new(VERSION);
        for index in 0..500 {
            report.push(&json!({"event":"runtime","unix_ms":index,"latency_ms":index}));
        }
        assert_eq!(report.events.len(), MAX_EVENTS);
        assert_eq!(report.events[0]["latency_ms"], 372);
        assert_eq!(report.bytes(), report.bytes());
        assert!(report.bytes().unwrap().len() < MAX_BYTES);
    }

    #[test]
    fn settings_default_on_and_persist_opt_out() {
        let old: crate::settings::Settings = serde_json::from_str("{}").unwrap();
        assert!(old.remote_diagnostics.0);
        let off: crate::settings::Settings =
            serde_json::from_str(r#"{"remote_diagnostics":false}"#).unwrap();
        assert!(!off.remote_diagnostics.0);
        assert_eq!(
            serde_json::to_value(off).unwrap()["remote_diagnostics"],
            false
        );
    }

    #[test]
    fn the_reader_code_of_an_unreadable_pass_stays_out_of_the_report() {
        let raw = json!({"event": "runtime", "unix_ms": 1, "rewrite_passed": "unreadable",
            "unreadable": "text_pattern_unavailable"});
        assert_eq!(event(&raw), Some(json!({"event": "runtime", "unix_ms": 1, "rewrite_passed": "unreadable"})));
    }

    #[test]
    fn every_rewrite_pass_code_survives_the_report_filter() {
        for reason in crate::keys::RewritePass::ALL {
            let raw = json!({"event": "runtime", "unix_ms": 1, "rewrite_passed": reason.code()});
            assert_eq!(event(&raw).map(|e| e["rewrite_passed"].clone()), Some(json!(reason.code())), "{reason:?}");
        }
    }

    /// The receiver on the server checks the same closed labels: a label the client sends and the receiver does not
    /// know makes it refuse the whole report.
    #[test]
    fn the_receiver_knows_every_label() {
        let server = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/diagnostics/server.py"))
            .expect("tools/diagnostics/server.py");
        for (key, allowed) in LABELS {
            let start = server.find(&format!("\"{key}\": frozenset([")).unwrap_or_else(|| panic!("{key} missing in EVENT_ENUMS"));
            let end = start + server[start..].find("])").expect("closed frozenset");
            let set = &server[start..end];
            for value in *allowed {
                assert!(set.contains(&format!("\"{value}\"")), "{key}: {value} missing in EVENT_ENUMS");
            }
        }
    }
}
