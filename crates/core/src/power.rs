//! Battery settings: what changes while the machine runs on battery.
//!
//! Three options, each off by default: suggestions only by the force key ([`crate::suggest::Silence::Battery`]), a
//! lighter model ([`lighter_model`]), a shorter «Maximum Completion Length» ([`effective_length`]). The power state
//! comes from a [`PowerSource`] (on Windows `GetSystemPowerStatus` in `writepilot-engine`); [`PowerWatch`] polls it
//! every [`POLL_MS`] and reports a change. An unknown state counts as mains power. Switching the model is a restart of
//! the engine worker with another file, done by the application on this decision; nothing is downloaded on battery.

use serde::{Deserialize, Serialize};

use crate::catalog;
use crate::hardware::Power;
use crate::prompt::CompletionLength;
use crate::setup::FIRST_MODEL_LADDER;

/// The power state is read this often: a change of power is not urgent.
pub const POLL_MS: u64 = 10_000;

/// «Battery Settings»: all off by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BatterySettings {
    /// «Show completions only when I ask».
    pub on_demand_only: bool,
    /// «Switch to a lighter model».
    pub lighter_model: bool,
    /// «Suggest shorter completions».
    pub shorter: bool,
}

/// Where the power state comes from.
pub trait PowerSource {
    fn power(&mut self) -> Power;
}

/// Only [`Power::Battery`] is battery; [`Power::Unknown`] counts as mains.
pub fn is_battery(p: Power) -> bool {
    p == Power::Battery
}

/// One step shorter: Long → Medium → Short; Short stays Short.
pub fn one_step_shorter(length: CompletionLength) -> CompletionLength {
    match length {
        CompletionLength::Long => CompletionLength::Medium,
        CompletionLength::Medium | CompletionLength::Short => CompletionLength::Short,
    }
}

/// The completion length in force: one step shorter on battery with «Suggest shorter completions».
pub fn effective_length(
    length: CompletionLength,
    battery: &BatterySettings,
    on_battery: bool,
) -> CompletionLength {
    if on_battery && battery.shorter {
        one_step_shorter(length)
    } else {
        length
    }
}

/// The lighter model to run on battery instead of catalog model `current`, out of the catalog models on disk
/// (`on_disk`, catalog ids): the next model below it on the first-model ladder ([`FIRST_MODEL_LADDER`]); for a model
/// outside the ladder, the heaviest ladder model on disk whose file is smaller ([`lighter_than`]). `None` = keep the
/// current model (nothing lighter on disk, or `current` is not in the catalog).
pub fn lighter_model(current: &str, on_disk: &[&str]) -> Option<&'static str> {
    if let Some(i) = FIRST_MODEL_LADDER.iter().position(|id| *id == current) {
        return FIRST_MODEL_LADDER[i + 1..]
            .iter()
            .copied()
            .find(|id| on_disk.contains(id));
    }
    lighter_than(catalog::model(current)?.size_bytes, on_disk)
}

/// The heaviest model of the first-model ladder on disk whose file is smaller than `bytes`: for a model outside the
/// ladder, including the user's own `.gguf` file (its size on disk).
pub fn lighter_than(bytes: u64, on_disk: &[&str]) -> Option<&'static str> {
    FIRST_MODEL_LADDER
        .iter()
        .filter(|id| on_disk.contains(id))
        .filter_map(|id| catalog::model(id))
        .filter(|m| m.size_bytes < bytes)
        .max_by_key(|m| m.size_bytes)
        .map(|m| m.id)
}

/// Polls a [`PowerSource`] no more often than [`POLL_MS`] and reports a change of «on battery». It starts as on mains:
/// the first poll reports only battery.
#[derive(Debug, Clone, Default)]
pub struct PowerWatch {
    last_poll: Option<u64>,
    on_battery: bool,
}

impl PowerWatch {
    pub fn new() -> PowerWatch {
        PowerWatch::default()
    }

    /// The state as of the last poll.
    pub fn on_battery(&self) -> bool {
        self.on_battery
    }

    /// The clock reading at which [`PowerWatch::poll`] reads the source again.
    pub fn next_poll(&self) -> u64 {
        self.last_poll.map_or(0, |t| t + POLL_MS)
    }

    /// Reads the source if [`POLL_MS`] passed since the last read; `Some(on_battery)` when the state changed.
    pub fn poll(&mut self, source: &mut dyn PowerSource, now: u64) -> Option<bool> {
        if self.last_poll.is_some_and(|t| now < t + POLL_MS) {
            return None;
        }
        self.last_poll = Some(now);
        let on = is_battery(source.power());
        (on != self.on_battery).then(|| {
            self.on_battery = on;
            on
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shorter_goes_one_step_down_only_on_battery_with_the_option() {
        assert_eq!(
            one_step_shorter(CompletionLength::Long),
            CompletionLength::Medium
        );
        assert_eq!(
            one_step_shorter(CompletionLength::Medium),
            CompletionLength::Short
        );
        assert_eq!(
            one_step_shorter(CompletionLength::Short),
            CompletionLength::Short
        );
        let on = BatterySettings {
            shorter: true,
            ..BatterySettings::default()
        };
        assert_eq!(
            effective_length(CompletionLength::Long, &on, true),
            CompletionLength::Medium
        );
        assert_eq!(
            effective_length(CompletionLength::Long, &on, false),
            CompletionLength::Long
        );
        assert_eq!(
            effective_length(CompletionLength::Long, &BatterySettings::default(), true),
            CompletionLength::Long
        );
    }

    #[test]
    fn all_battery_options_are_off_by_default() {
        assert_eq!(
            BatterySettings::default(),
            BatterySettings {
                on_demand_only: false,
                lighter_model: false,
                shorter: false
            }
        );
    }

    #[test]
    fn lighter_model_is_the_next_one_down_the_ladder_on_disk() {
        assert_eq!(
            lighter_model("gemma-4-e4b", &["gemma-4-e4b", "gemma-4-e2b"]),
            Some("gemma-4-e2b")
        );
        assert_eq!(
            lighter_model("gemma-4-e4b", &["gemma-4-e4b", "gemma-3-1b"]),
            Some("gemma-3-1b")
        );
        assert_eq!(
            lighter_model("gemma-4-e2b", &["gemma-4-e4b", "gemma-4-e2b", "qwen3-1.7b"]),
            Some("qwen3-1.7b")
        );
        // outside the ladder: the heaviest ladder model on disk that is smaller
        assert_eq!(
            lighter_model("qwen3-8b", &["qwen3-8b", "gemma-4-e2b", "gemma-4-e4b"]),
            Some("gemma-4-e4b")
        );
        // Qwen 3 4B (2.50 GB) is smaller than both Gemma 4 files (E2B 2.84 GB)
        assert_eq!(
            lighter_model(
                "qwen3-4b",
                &["qwen3-4b", "gemma-4-e4b", "gemma-4-e2b", "qwen3-1.7b"]
            ),
            Some("qwen3-1.7b")
        );
        // nothing lighter on disk
        assert_eq!(
            lighter_model("gemma-3-1b", &["gemma-3-1b", "gemma-4-e4b"]),
            None
        );
        assert_eq!(
            lighter_model("gemma-4-e2b", &["gemma-4-e2b", "gemma-4-e4b"]),
            None
        );
        assert_eq!(
            lighter_model("qwen3-8b", &["qwen3-8b", "qwen3-4b"]),
            None,
            "only ladder models are taken"
        );
        assert_eq!(lighter_model("not-in-catalog", &["gemma-3-1b"]), None);
        // the user's own file by its size
        assert_eq!(
            lighter_than(1_000_000_000, &["gemma-3-1b", "qwen3-1.7b"]),
            Some("gemma-3-1b")
        );
        assert_eq!(lighter_than(500_000_000, &["gemma-3-1b"]), None);
    }

    struct Fake {
        power: Power,
        reads: usize,
    }

    impl PowerSource for Fake {
        fn power(&mut self) -> Power {
            self.reads += 1;
            self.power
        }
    }

    #[test]
    fn power_watch_reports_a_change_once_and_polls_at_most_every_ten_seconds() {
        let mut src = Fake {
            power: Power::Ac,
            reads: 0,
        };
        let mut w = PowerWatch::new();
        assert_eq!(w.poll(&mut src, 1_000), None, "starts on mains");
        assert_eq!(src.reads, 1);
        src.power = Power::Battery;
        assert_eq!(
            w.poll(&mut src, 1_000 + POLL_MS - 1),
            None,
            "too early: the source is not read"
        );
        assert_eq!(src.reads, 1);
        assert_eq!(w.next_poll(), 1_000 + POLL_MS);
        assert_eq!(w.poll(&mut src, 1_000 + POLL_MS), Some(true));
        assert!(w.on_battery());
        assert_eq!(
            w.poll(&mut src, 1_000 + 2 * POLL_MS),
            None,
            "the same state is not reported again"
        );
        assert_eq!(src.reads, 3);
        // unknown counts as mains
        src.power = Power::Unknown;
        assert_eq!(w.poll(&mut src, 1_000 + 3 * POLL_MS), Some(false));
        assert!(!w.on_battery());
        // a battery at the very first poll is reported
        let mut src = Fake {
            power: Power::Battery,
            reads: 0,
        };
        assert_eq!(PowerWatch::new().poll(&mut src, 0), Some(true));
    }
}
