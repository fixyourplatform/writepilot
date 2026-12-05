//! Explicit smoke check of the real HTTPS transport; sends synthetic technical fields only.
//! Run manually with `cargo run -p writepilot-core --example technical_report -- --send-synthetic`.
fn main() {
    assert_eq!(std::env::args().nth(1).as_deref(), Some("--send-synthetic"));
    let mut report = writepilot_core::telemetry::Report::new("0.1.0-20261115-0000000");
    report.clean_exit = true;
    report.push(&serde_json::json!({"event":"runtime", "engine":"ready", "latency_ms":17,
        "text":"SYNTHETIC-MUST-NOT-LEAVE-THE-CLIENT"}));
    assert!(!String::from_utf8(report.bytes().unwrap()).unwrap().contains("MUST-NOT"));
    assert!(writepilot_core::telemetry::send(&report), "HTTPS receiver did not acknowledge the report");
    println!("SYNTHETIC_REPORT: {} accepted via production HTTPS transport", report.report_id);
}
