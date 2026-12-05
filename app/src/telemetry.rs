//! Application bridge to the text-free technical report journal.
use std::{path::Path, sync::OnceLock};
use writepilot_core::telemetry::{Recorder, Reports, Status};

static RECORDER: OnceLock<Recorder> = OnceLock::new();

pub fn start(local: &Path, mode: Reports) {
    // Development and UI probes never upload synthetic test activity to the production receiver.
    if crate::probe_step().is_some() {
        return;
    }
    if let Some(build) = crate::updater::build() {
        if writepilot_core::telemetry::release_version(&build.version) {
            let _ = RECORDER.set(Recorder::start_with_recovery(
                local.join("technical-reports"),
                &build.version,
                mode,
                crate::telemetry_crash::enrich,
            ));
        }
    }
}
pub fn record(line: &serde_json::Value) {
    if let Some(r) = RECORDER.get() {
        r.record(line);
    }
}
pub fn set_mode(mode: Reports) {
    if let Some(r) = RECORDER.get() {
        r.set_mode(mode);
    }
}
pub fn finish() {
    if let Some(r) = RECORDER.get() {
        r.finish();
    }
}
pub fn status() -> Status {
    RECORDER.get().map(Recorder::status).unwrap_or(Status {
        enabled: false,
        last_sent_ms: None,
        pending: false,
        state: "disabled",
    })
}
