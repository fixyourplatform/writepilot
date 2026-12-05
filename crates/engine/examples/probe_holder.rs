//! Test helper, not part of the product: a process that runs a probe through `probe::run_with_timeout`, as the program
//! runs `writepilot-engine devices` for every bundle at its start, and is killed while the probe still runs (test
//! `death_of_the_starter_terminates_a_running_bundle_probe`). The probe is this program again with `sleep`: it prints
//! nothing and waits two minutes, as a probe stuck in a driver call would.
//!
//! probe_holder | probe_holder sleep

use std::process::Command;
use std::time::Duration;

use writepilot_engine::probe::run_with_timeout;

fn main() {
    if std::env::args().nth(1).as_deref() == Some("sleep") {
        std::thread::sleep(Duration::from_secs(120));
        return;
    }
    let mut probe = Command::new(std::env::current_exe().expect("own path"));
    probe.arg("sleep");
    let _ = run_with_timeout(probe, Duration::from_secs(120));
}
