//! The choice on this machine, without Windows: the engine supplies
//! the hardware, the result of trying each llama.cpp bundle and a function that runs the speed probe; [`decide`] walks
//! the steps and returns everything it saw and chose.
//!
//! Steps: accelerator order by hardware ([`accelerator_order`]) → the llama.cpp device of each entry from the bundle
//! probes ([`match_device`]) → memory check against the free memory of that device (for a card: the smaller of what
//! the bundle probe saw and "total minus in use by all programs") → the models of the choice that fit and are on
//! disk. The models of the choice are those of the first-model rule ([`FIRST_MODEL_LADDER`]),
//! or the one model the user chose ([`UserChoice`]). → speed probe of one model on the accelerator and on the
//! processor: the accelerator is taken only if it is faster ([`choose_device`]); when no model on disk fits the
//! processor, the accelerator is measured against the latency target instead → speed probe of the models on the
//! chosen device from the largest: the first whose worst 5 % meets the target, otherwise the lightest one marked as
//! not keeping up, with the next lighter model of the rule named for download.
//!
//! Speed results are kept in [`SpeedCache`] under the key "model, device, driver version, llama.cpp release": a new
//! driver means a new probe. A positive result holds 30 days, a negative one a day ([`SpeedRecord::is_fresh`]).

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::catalog::{CatalogModel, LLAMA_RELEASE, PromptFormat};
use crate::hardware::{GpuKind, Hardware};
use crate::select::{self, Accelerator, Device, DeviceSpeed, accelerator_order, choose_device};

/// A device as one llama.cpp bundle registered it (`writepilot-engine devices`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbedDevice {
    /// `CUDA0`, `Vulkan1`, `CPU`.
    pub name: String,
    pub description: String,
    /// `cpu`, `gpu`, `igpu` or `accel`.
    pub kind: String,
    pub free_bytes: u64,
    pub total_bytes: u64,
}

/// What trying one bundle showed: its devices, or why it is not usable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleProbe {
    pub accelerator: Accelerator,
    pub lib: PathBuf,
    pub cudart: Option<PathBuf>,
    pub devices: Vec<ProbedDevice>,
    /// Set when the bundle cannot serve its accelerator: it did not load, timed out, crashed, or registered no device
    /// of its backend (for CUDA without its runtime: the Windows error of `ggml-cuda.dll`).
    pub failure: Option<String>,
}

/// Prefix of llama.cpp device names of an accelerator's backend.
pub fn backend_prefix(accelerator: Accelerator) -> &'static str {
    match accelerator {
        Accelerator::Cuda => "CUDA",
        Accelerator::Vulkan => "Vulkan",
        Accelerator::Cpu => "CPU",
    }
}

/// Lower case, `(R)` and `(TM)` dropped, runs of spaces collapsed: DXGI and Vulkan spell the same card slightly
/// differently.
fn normalize(name: &str) -> String {
    let lower = name.to_lowercase().replace("(r)", "").replace("(tm)", "");
    lower.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The llama.cpp device of `device` (an entry of the accelerator order). For a card: a device of the accelerator's
/// backend whose description is the card's name (with several such, by position among the cards of that name); if
/// no description matches and the backend has exactly one discrete device, that one. For the processor: the processor bundle. Errors name the reason for the report.
pub fn match_device<'a>(hw: &Hardware, device: Device, bundles: &'a [BundleProbe]) -> Result<(&'a BundleProbe, Option<&'a ProbedDevice>), String> {
    let probe = bundles
        .iter()
        .find(|b| b.accelerator == device.accelerator)
        .ok_or_else(|| format!("no {} library bundle on disk", backend_prefix(device.accelerator)))?;
    if let Some(f) = &probe.failure {
        return Err(f.clone());
    }
    let Some(gpu_index) = device.gpu else { return Ok((probe, None)) };
    let gpu = hw.gpus.get(gpu_index).ok_or_else(|| format!("no card with index {gpu_index}"))?;
    let prefix = backend_prefix(device.accelerator).to_lowercase();
    let own: Vec<&ProbedDevice> = probe
        .devices
        .iter()
        .filter(|d| d.name.to_lowercase().starts_with(&prefix) && (d.kind == "gpu" || d.kind == "igpu"))
        .collect();
    let exact: Vec<&&ProbedDevice> = own.iter().filter(|d| normalize(&d.description) == normalize(&gpu.name)).collect();
    let discrete: Vec<&&ProbedDevice> = own.iter().filter(|d| d.kind == "gpu").collect();
    // Several cards of the same model (two identical cards): the n-th card of that name in the adapter order takes
    // the n-th device of that name, or the first one when the counts differ.
    let rank = hw.gpus[..gpu_index].iter().filter(|g| normalize(&g.name) == normalize(&gpu.name)).count();
    let chosen = match (exact.as_slice(), discrete.as_slice()) {
        ([], [one]) => Some(**one),
        ([], _) => None,
        (some, _) => Some(**some.get(rank).unwrap_or(&some[0])),
    };
    chosen.map(|d| (probe, Some(d))).ok_or_else(|| {
        let names: Vec<String> = own.iter().map(|d| format!("{} ({})", d.name, d.description)).collect();
        format!("no single {} device for {}; registered: {}", backend_prefix(device.accelerator), gpu.name, if names.is_empty() { "none".into() } else { names.join(", ") })
    })
}

/// Threads for llama.cpp on the processor: the performance cores (on hybrid processors the efficiency cores slow the
/// whole computation down), or the physical cores when the processor has one class; at most 8, as measurements
/// showed.
pub fn cpu_threads(hw: &Hardware) -> i32 {
    hw.cpu.performance_cores.unwrap_or(hw.cpu.physical_cores).clamp(1, 8) as i32
}

/// Threads of a worker whose layers are all on a card: llama-bench of the product bundle on the RTX 5080,
/// Qwen3-8B Q4_K_M, all layers on CUDA0, 5 rounds in rotating order: 1 / 2 / 8 threads gave 77.7 / 77.7 / 74.9 tokens/s
/// generation and the same ~2100 tokens/s prompt, one busy core in each.
pub const GPU_THREADS: i32 = 2;

/// Threads a worker actually runs on `device` (llama.cpp device name or `cpu`, any case) when `requested` were asked:
/// the processor gets them as asked, a card at most [`GPU_THREADS`].
pub fn worker_threads(device: &str, requested: i32) -> i32 {
    if device.eq_ignore_ascii_case("cpu") { requested } else { requested.min(GPU_THREADS) }
}

/// Nearest-rank percentile of a sorted slice (as in the measurements): `p` in 0..=1.
pub fn percentile(sorted: &[f64], p: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let idx = ((p * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len()) - 1;
    Some(sorted[idx])
}

/// Result of typing a text letter by letter through the engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TypingStats {
    /// Letters typed.
    pub keys: u32,
    /// Keys for which the model was called.
    pub model_calls: u32,
    /// Keys that matched the next letter of the shown suggestion: no model call.
    pub skipped: u32,
    /// Model calls that produced a first whole word (the time samples).
    pub first_word_samples: u32,
    pub first_word_p50_ms: Option<f64>,
    pub first_word_p95_ms: Option<f64>,
    pub first_word_max_ms: Option<f64>,
    /// Prompt reading speed from the worker's ready message.
    pub prompt_tokens_per_s: f64,
    pub model_load_ms: f64,
    pub warmup_ms: f64,
}

impl TypingStats {
    /// `samples`: times from key press to the first word, milliseconds, in any order.
    pub fn new(keys: u32, model_calls: u32, skipped: u32, mut samples: Vec<f64>) -> TypingStats {
        samples.sort_by(f64::total_cmp);
        TypingStats {
            keys,
            model_calls,
            skipped,
            first_word_samples: samples.len() as u32,
            first_word_p50_ms: percentile(&samples, 0.5),
            first_word_p95_ms: percentile(&samples, 0.95),
            first_word_max_ms: samples.last().copied(),
            prompt_tokens_per_s: 0.0,
            model_load_ms: 0.0,
            warmup_ms: 0.0,
        }
    }
}

/// Under what a speed result is kept: the same model on the same device with the same driver and llama.cpp release
/// runs at the same speed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeedKey {
    pub model: String,
    /// Accelerator and device description (`Cuda NVIDIA GeForce RTX 5080`, `Cpu Intel(R) Core(TM) Ultra 9 285K`).
    pub device: String,
    /// Driver of the card; empty for the processor.
    pub driver_version: String,
    pub llama_release: String,
}

/// How long a positive speed result holds: the model kept up on this device (and the accelerator beat the processor).
pub const POSITIVE_RESULT_TTL_S: u64 = 30 * 24 * 3600;

/// How long a negative result holds ("the accelerator is slower than the processor", "does not keep up"): a probe
/// taken while another program loaded the card must not keep the program on the processor for good.
pub const NEGATIVE_RESULT_TTL_S: u64 = 24 * 3600;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpeedRecord {
    pub key: SpeedKey,
    pub stats: TypingStats,
    /// When the probe ran, seconds since the Unix epoch; 0 in files written before the field existed (expired).
    #[serde(default)]
    pub taken_unix_s: u64,
    /// The model kept up on this device and, for a card, the card was not slower than the processor.
    #[serde(default)]
    pub positive: bool,
}

impl SpeedRecord {
    /// Still valid at `now_unix_s`: within [`POSITIVE_RESULT_TTL_S`] or [`NEGATIVE_RESULT_TTL_S`] of the probe. A
    /// record from the future (the clock was set back) is not trusted.
    pub fn is_fresh(&self, now_unix_s: u64) -> bool {
        let ttl = if self.positive { POSITIVE_RESULT_TTL_S } else { NEGATIVE_RESULT_TTL_S };
        self.taken_unix_s <= now_unix_s && now_unix_s - self.taken_unix_s <= ttl
    }
}

/// Speed results kept between runs in the application's state directory. Holds no user text: the probe types a
/// built-in text.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SpeedCache {
    pub records: Vec<SpeedRecord>,
}

impl SpeedCache {
    /// The saved cache; empty if the file is missing or unreadable (the probe then simply runs again).
    pub fn load(path: &Path) -> SpeedCache {
        fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Writes through a temporary file and a rename, so a crash never leaves half a file.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, path)
    }

    /// The result under `key` if it is still fresh at `now_unix_s`.
    pub fn get(&self, key: &SpeedKey, now_unix_s: u64) -> Option<&TypingStats> {
        self.records.iter().find(|r| r.key == *key && r.is_fresh(now_unix_s)).map(|r| &r.stats)
    }

    pub fn put(&mut self, key: SpeedKey, stats: TypingStats, positive: bool, now_unix_s: u64) {
        self.records.retain(|r| r.key != key);
        self.records.push(SpeedRecord { key, stats, taken_unix_s: now_unix_s, positive });
    }

    /// Marks a result negative (a card that lost to the processor): it then expires after a day.
    pub fn mark_negative(&mut self, key: &SpeedKey) {
        for r in self.records.iter_mut().filter(|r| r.key == *key) {
            r.positive = false;
        }
    }
}

/// Video memory a worker on a card needs free before it starts: checked against the system-wide usage of the adapter
/// right before every launch, restarts included.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VramNeed {
    /// Adapter LUID ([`crate::hardware::Gpu::luid`]).
    pub luid: u64,
    /// Dedicated memory of the adapter.
    pub total_bytes: u64,
    /// The model with both contexts plus the headroom.
    pub need_bytes: u64,
}

impl VramNeed {
    /// `Err` with the reason when `used_bytes` (all programs) leaves less than the need.
    pub fn check(&self, used_bytes: u64) -> Result<(), String> {
        let free = self.total_bytes.saturating_sub(used_bytes);
        if free >= self.need_bytes {
            Ok(())
        } else {
            Err(format!(
                "not enough free video memory: the model with both contexts needs {} MiB, {} MiB of {} MiB are in use by all programs ({} MiB free)",
                self.need_bytes >> 20,
                used_bytes >> 20,
                self.total_bytes >> 20,
                free >> 20
            ))
        }
    }
}

/// One speed probe the caller must run: type the built-in text with the model on this device.
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeRequest<'a> {
    /// Catalog id, or `file:<name>:<size>` for the user's own file.
    pub model_id: &'a str,
    pub prompt_format: PromptFormat,
    pub model_path: &'a Path,
    pub accelerator: Accelerator,
    pub lib: &'a Path,
    pub cudart: Option<&'a Path>,
    /// llama.cpp device name or `cpu`.
    pub device: &'a str,
    pub threads: i32,
    /// For a card whose adapter id is known: what must be free before the worker starts.
    pub vram: Option<VramNeed>,
}

/// A start of `writepilot-engine` by the first run, for the application log: the bundle probe runs
/// `writepilot-engine devices` once per library bundle, the speed probe a worker per probed device.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EngineLaunch<'a> {
    Devices { accelerator: Accelerator },
    SpeedProbe { accelerator: Accelerator, device: &'a str, model_id: &'a str, threads: i32 },
}

impl EngineLaunch<'_> {
    /// The launch of this speed probe.
    pub fn speed_probe<'a>(r: &ProbeRequest<'a>) -> EngineLaunch<'a> {
        EngineLaunch::SpeedProbe { accelerator: r.accelerator, device: r.device, model_id: r.model_id, threads: worker_threads(r.device, r.threads) }
    }

    /// The log line: closed values only. The model is named by its catalog id; the user's own file (`file:<name>:<size>`)
    /// is left out with its name.
    pub fn log_line(&self) -> serde_json::Value {
        match *self {
            EngineLaunch::Devices { accelerator } => {
                serde_json::json!({"event": "engine_launch", "mode": "devices", "accelerator": accelerator, "device": null, "model": null})
            }
            EngineLaunch::SpeedProbe { accelerator, device, model_id, threads } => serde_json::json!({
                "event": "engine_launch", "mode": "speed_probe", "accelerator": accelerator, "device": device,
                "model": crate::catalog::model(model_id).map(|m| m.id), "threads": threads,
            }),
        }
    }
}

/// What [`decide`] found out about one entry of the accelerator order.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DeviceCheck {
    pub device: Device,
    /// llama.cpp device name, `cpu` for the processor; `None` if no device matched.
    pub llama_device: Option<String>,
    pub description: Option<String>,
    /// Memory the model may take: free video memory minus headroom, or installed memory minus the system reserve.
    pub budget_bytes: u64,
    /// Dedicated video memory in use by all programs, when the system counter was read.
    pub system_used_bytes: Option<u64>,
    /// Models of the choice that fit, largest first.
    pub candidates: Vec<String>,
    /// Those of them that are on disk.
    pub on_disk: Vec<String>,
    /// Why this entry is not usable.
    pub skipped: Option<String>,
}

/// One speed probe as reported.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProbeReport {
    pub model: String,
    pub accelerator: Accelerator,
    pub device: String,
    pub cached: bool,
    pub stats: Option<TypingStats>,
    pub failure: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Decision {
    pub threads: i32,
    pub checks: Vec<DeviceCheck>,
    pub probes: Vec<ProbeReport>,
    /// Chosen device; `None` when nothing can run (no usable processor bundle) or no model is on disk yet.
    pub device: Option<Device>,
    pub accelerator: Option<Accelerator>,
    pub llama_device: Option<String>,
    pub lib: Option<PathBuf>,
    pub cudart: Option<PathBuf>,
    pub model: Option<String>,
    /// `false` when no candidate meets the latency target and the lightest one was taken (shown to the user as "does
    /// not keep up with typing"), or when nothing was chosen.
    pub keeps_up: bool,
    pub target_p95_ms: f64,
    /// The model to download when none of the choice is on disk: by the first-model rule ([`FIRST_MODEL_LADDER`]), or
    /// the model the user chose.
    pub download_first: Option<String>,
    /// The chosen model does not keep up: the next lighter model of [`FIRST_MODEL_LADDER`] that fits the chosen device
    /// and is not on disk yet (the step down after the speed probe).
    pub download_next: Option<String>,
    /// The model the program recommends for this machine: the one its own choice takes
    /// without the user's choice. Set whether or not the user chose another model; `None` when no model of the
    /// first-model ladder fits.
    pub recommended: Option<String>,
    /// Why the model the user chose cannot be used here (it fits no device); the choice then falls back to the models
    /// of the first-model rule on disk.
    pub user_choice_problem: Option<String>,
    /// Why nothing was chosen.
    pub problem: Option<String>,
}

/// The models the program downloads and chooses by itself, heaviest first. The
/// other catalog models take part only when the user chose one.
pub const FIRST_MODEL_LADDER: [&str; 4] = ["gemma-4-e4b", "gemma-4-e2b", "qwen3-1.7b", "gemma-3-1b"];

/// A model the user chose himself: any catalog model or an own `.gguf` file.
#[derive(Debug, Clone, PartialEq)]
pub enum UserChoice {
    /// On disk when it is among [`Inputs::models`].
    Catalog(&'static CatalogModel),
    /// The user's file (checked by `ModelSource::user_file`); its memory is estimated from the file size.
    File { path: PathBuf, size_bytes: u64, prompt_format: PromptFormat },
}

/// Everything [`decide`] needs from the machine.
pub struct Inputs<'a> {
    pub hw: &'a Hardware,
    pub bundles: &'a [BundleProbe],
    /// Catalog models on disk with their paths.
    pub models: &'a [(&'static CatalogModel, PathBuf)],
    pub target_p95_ms: f64,
    /// The model chosen in the settings, if the user chose one.
    pub user_choice: Option<&'a UserChoice>,
    /// Current time, seconds since the Unix epoch: the age of cached speed results is measured against it.
    pub now_unix_s: u64,
}

/// A model taking part in the choice.
#[derive(Debug, Clone)]
struct Cand {
    id: String,
    size_bytes: u64,
    prompt_format: PromptFormat,
    catalog: Option<&'static CatalogModel>,
    path: Option<PathBuf>,
}

impl Cand {
    fn of_catalog(m: &'static CatalogModel, inputs: &Inputs) -> Cand {
        let path = inputs.models.iter().find(|(d, _)| d.id == m.id).map(|(_, p)| p.clone());
        Cand { id: m.id.to_string(), size_bytes: m.size_bytes, prompt_format: m.prompt_format, catalog: Some(m), path }
    }

    fn of_choice(choice: &UserChoice, inputs: &Inputs) -> Cand {
        match choice {
            UserChoice::Catalog(m) => Cand::of_catalog(m, inputs),
            UserChoice::File { path, size_bytes, prompt_format } => {
                Cand { id: user_file_id(path, *size_bytes), size_bytes: *size_bytes, prompt_format: *prompt_format, catalog: None, path: Some(path.clone()) }
            }
        }
    }

    /// Memory with both contexts, without headroom ([`select::memory_need`]; a user file is estimated like an
    /// unmeasured catalog model).
    fn need(&self, accelerator: Accelerator) -> u64 {
        match self.catalog {
            Some(m) => select::memory_need(m, accelerator).bytes,
            None => user_file_need_bytes(self.size_bytes),
        }
    }
}

/// The id of the user's own file in the choice and in the speed cache: its name and size.
pub fn user_file_id(path: &Path, size_bytes: u64) -> String {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    format!("file:{name}:{size_bytes}")
}

/// Memory the user's own file needs with both contexts, without headroom: estimated like an unmeasured catalog model.
pub fn user_file_need_bytes(size_bytes: u64) -> u64 {
    size_bytes + select::UNMEASURED_OVERHEAD_BYTES + select::SECOND_CONTEXT_BYTES
}

/// The speed key of a model on a checked device.
pub fn speed_key(hw: &Hardware, model_id: &str, check: &DeviceCheck) -> SpeedKey {
    let (description, driver) = match check.device.gpu.and_then(|i| hw.gpus.get(i)) {
        Some(gpu) => (check.description.clone().unwrap_or_else(|| gpu.name.clone()), gpu.driver_version.clone()),
        None => (hw.cpu.name.clone(), String::new()),
    };
    SpeedKey {
        model: model_id.to_string(),
        device: format!("{:?} {description}", check.device.accelerator),
        driver_version: driver,
        llama_release: LLAMA_RELEASE.to_string(),
    }
}

struct Run<'a, 'p> {
    inputs: &'a Inputs<'a>,
    cache: &'a mut SpeedCache,
    probe: &'p mut dyn FnMut(&ProbeRequest) -> Result<TypingStats, String>,
    threads: i32,
    reports: Vec<ProbeReport>,
}

impl Run<'_, '_> {
    /// Worst 5 % of `model` on the checked device: from the cache or a new probe (stored in the cache).
    fn p95(&mut self, model: &Cand, check: &DeviceCheck) -> Option<f64> {
        let key = speed_key(self.inputs.hw, &model.id, check);
        let device = check.llama_device.clone().unwrap_or_default();
        if let Some(r) = self.reports.iter().find(|r| r.model == model.id && r.accelerator == check.device.accelerator && r.device == device) {
            return r.stats.as_ref().and_then(|s| s.first_word_p95_ms);
        }
        if let Some(stats) = self.cache.get(&key, self.inputs.now_unix_s) {
            let p = stats.first_word_p95_ms;
            self.reports.push(ProbeReport { model: model.id.clone(), accelerator: check.device.accelerator, device, cached: true, stats: Some(stats.clone()), failure: None });
            return p;
        }
        let (bundle, _) = match_device(self.inputs.hw, check.device, self.inputs.bundles).ok()?;
        let path = model.path.clone()?;
        let gpu = check.device.gpu.and_then(|i| self.inputs.hw.gpus.get(i));
        let vram = gpu.and_then(|g| {
            g.luid.map(|luid| VramNeed { luid, total_bytes: g.dedicated_memory_bytes, need_bytes: model.need(check.device.accelerator) + select::VRAM_HEADROOM_BYTES })
        });
        let request = ProbeRequest {
            model_id: &model.id,
            prompt_format: model.prompt_format,
            model_path: &path,
            accelerator: check.device.accelerator,
            lib: &bundle.lib,
            cudart: bundle.cudart.as_deref(),
            device: &device,
            threads: self.threads,
            vram,
        };
        let result = (self.probe)(&request).and_then(|s| match s.first_word_p95_ms {
            Some(_) => Ok(s),
            None => Err("the probe produced no suggestion with a whole word".to_string()),
        });
        let report = ProbeReport { model: model.id.clone(), accelerator: check.device.accelerator, device, cached: false, stats: None, failure: None };
        match result {
            Ok(stats) => {
                let p = stats.first_word_p95_ms;
                let positive = p.is_some_and(|t| t <= self.inputs.target_p95_ms);
                self.cache.put(key, stats.clone(), positive, self.inputs.now_unix_s);
                self.reports.push(ProbeReport { stats: Some(stats), ..report });
                p
            }
            Err(e) => {
                self.reports.push(ProbeReport { failure: Some(e), ..report });
                None
            }
        }
    }
}

fn check_device(inputs: &Inputs, device: Device, pool: &[Cand]) -> DeviceCheck {
    let mut check = DeviceCheck {
        device,
        llama_device: None,
        description: None,
        budget_bytes: 0,
        system_used_bytes: None,
        candidates: Vec::new(),
        on_disk: Vec::new(),
        skipped: None,
    };
    match match_device(inputs.hw, device, inputs.bundles) {
        Err(e) => check.skipped = Some(e),
        Ok((_, matched)) => {
            check.llama_device = Some(matched.map_or_else(|| "cpu".to_string(), |d| d.name.clone()));
            check.description = matched.map(|d| d.description.clone());
            check.budget_bytes = match matched {
                Some(d) => {
                    // The bundle probe sees only its own process; the system counter sees every program on the card.
                    let gpu = device.gpu.and_then(|i| inputs.hw.gpus.get(i));
                    check.system_used_bytes = gpu.and_then(|g| g.dedicated_used_bytes);
                    let free = match (gpu, check.system_used_bytes) {
                        (Some(g), Some(used)) => d.free_bytes.min(g.dedicated_memory_bytes.saturating_sub(used)),
                        _ => d.free_bytes,
                    };
                    select::gpu_budget(free)
                }
                None => select::cpu_budget(inputs.hw),
            };
            let fit: Vec<&Cand> = pool.iter().filter(|m| m.need(device.accelerator) <= check.budget_bytes).collect();
            check.candidates = fit.iter().map(|m| m.id.clone()).collect();
            check.on_disk = fit.iter().filter(|m| m.path.is_some()).map(|m| m.id.clone()).collect();
            if check.candidates.is_empty() {
                let mut reason = format!("no model of the choice fits {} MiB", check.budget_bytes >> 20);
                if let (Some(used), Some(g)) = (check.system_used_bytes, device.gpu.and_then(|i| inputs.hw.gpus.get(i))) {
                    reason.push_str(&format!(" ({} MiB of {} MiB video memory in use by all programs)", used >> 20, g.dedicated_memory_bytes >> 20));
                }
                check.skipped = Some(reason);
            }
        }
    }
    check
}

fn pick<'c>(pool: &'c [Cand], ids: &[String]) -> Vec<&'c Cand> {
    pool.iter().filter(|m| ids.contains(&m.id)).collect()
}

/// The first-model rule over the device checks of [`FIRST_MODEL_LADDER`]: Gemma 4 E4B where
/// a discrete card holds it with both contexts, otherwise Gemma 4 E2B where it fits, otherwise Gemma 3 1B.
fn first_model(hw: &Hardware, checks: &[&DeviceCheck]) -> Option<String> {
    let fits_on = |id: &str, gpu_only: bool| {
        checks.iter().any(|c| {
            let discrete = c.device.gpu.and_then(|i| hw.gpus.get(i)).is_some_and(|g| g.kind != GpuKind::Integrated);
            (!gpu_only || discrete) && c.candidates.iter().any(|m| m == id)
        })
    };
    [("gemma-4-e4b", true), ("gemma-4-e2b", false), ("gemma-3-1b", false)].into_iter().find(|(id, gpu_only)| fits_on(id, *gpu_only)).map(|(id, _)| id.to_string())
}

/// Walks the steps in the module documentation. `probe` runs one speed probe (in the engine: a worker process and the
/// typing simulation); results land in `cache`, which the caller saves. [`Decision::recommended`] is worked out after
/// the probes, from the speed results they left in `cache`.
pub fn decide(inputs: &Inputs, cache: &mut SpeedCache, probe: &mut dyn FnMut(&ProbeRequest) -> Result<TypingStats, String>) -> Decision {
    let mut decision = choose(inputs, cache, probe);
    decision.recommended = recommend(inputs, cache);
    decision
}

/// The recommendation: the program's own choice without the user's, worked out without new probes.
/// It starts at the first-model rule and steps down [`FIRST_MODEL_LADDER`] past every model that the speed cache
/// shows missing the latency target on each usable device that holds it, as the choice itself steps down after its
/// probes. A model without speed results stays recommended: the choice would take it and probe it. When every model
/// that fits misses the target, the lightest of them is recommended, as the choice then takes it.
fn recommend(inputs: &Inputs, cache: &SpeedCache) -> Option<String> {
    let ladder: Vec<Cand> = FIRST_MODEL_LADDER.iter().filter_map(|id| crate::catalog::model(id)).map(|m| Cand::of_catalog(m, inputs)).collect();
    let checks: Vec<DeviceCheck> = accelerator_order(inputs.hw).into_iter().map(|d| check_device(inputs, d, &ladder)).collect();
    let usable: Vec<&DeviceCheck> = checks.iter().filter(|c| c.skipped.is_none()).collect();
    let first = first_model(inputs.hw, &usable)?;
    let start = FIRST_MODEL_LADDER.iter().position(|id| *id == first)?;
    let mut lightest = None;
    for id in &FIRST_MODEL_LADDER[start..] {
        let holders: Vec<&DeviceCheck> = usable.iter().copied().filter(|c| c.candidates.iter().any(|m| m == id)).collect();
        if holders.is_empty() {
            continue;
        }
        lightest = Some(id.to_string());
        let misses = |c: &&DeviceCheck| {
            cache.get(&speed_key(inputs.hw, id, c), inputs.now_unix_s).and_then(|s| s.first_word_p95_ms).is_some_and(|t| t > inputs.target_p95_ms)
        };
        if !holders.iter().all(misses) {
            return Some(id.to_string());
        }
    }
    lightest
}

fn choose(inputs: &Inputs, cache: &mut SpeedCache, probe: &mut dyn FnMut(&ProbeRequest) -> Result<TypingStats, String>) -> Decision {
    let threads = cpu_threads(inputs.hw);
    let order = accelerator_order(inputs.hw);
    let ladder: Vec<Cand> = FIRST_MODEL_LADDER.iter().filter_map(|id| crate::catalog::model(id)).map(|m| Cand::of_catalog(m, inputs)).collect();
    let mut user_choice_problem = None;
    let mut pool = ladder.clone();
    let mut by_user = false;
    if let Some(choice) = inputs.user_choice {
        let user = vec![Cand::of_choice(choice, inputs)];
        let checks: Vec<DeviceCheck> = order.iter().map(|&d| check_device(inputs, d, &user)).collect();
        if checks.iter().any(|c| c.skipped.is_none()) {
            pool = user;
            by_user = true;
        } else {
            let most = checks.iter().map(|c| c.budget_bytes).max().unwrap_or(0);
            let need = user[0].need(Accelerator::Cpu).min(user[0].need(Accelerator::Cuda));
            user_choice_problem = Some(format!(
                "the chosen model {} needs about {} MiB with both contexts, the most this machine has for a model is {} MiB",
                user[0].id,
                need >> 20,
                most >> 20
            ));
        }
    }
    let checks: Vec<DeviceCheck> = order.into_iter().map(|d| check_device(inputs, d, &pool)).collect();
    let usable: Vec<&DeviceCheck> = checks.iter().filter(|c| c.skipped.is_none()).collect();
    let mut decision = Decision {
        threads,
        checks: checks.clone(),
        probes: Vec::new(),
        device: None,
        accelerator: None,
        llama_device: None,
        lib: None,
        cudart: None,
        model: None,
        keeps_up: false,
        target_p95_ms: inputs.target_p95_ms,
        download_first: None,
        download_next: None,
        recommended: None,
        user_choice_problem,
        problem: None,
    };
    // The processor bundle must load (it is the last step of every ladder); that no model fits the processor's memory
    // is not a reason to stop: a card may hold one.
    let cpu_check = checks.iter().find(|c| c.device == Device::CPU).expect("the accelerator order ends with the processor");
    let Some(cpu) = Some(cpu_check).filter(|c| c.llama_device.is_some()) else {
        decision.problem = Some(format!("the processor bundle is not usable: {}", cpu_check.skipped.clone().unwrap_or_default()));
        return decision;
    };
    if usable.iter().all(|c| c.on_disk.is_empty()) {
        decision.download_first = if by_user { pool[0].catalog.is_some().then(|| pool[0].id.clone()) } else { first_model(inputs.hw, &usable) };
        decision.problem = Some(match &decision.download_first {
            Some(id) => format!("no model of the choice is on disk; download {id} first"),
            None => "no model of the choice fits this machine".into(),
        });
        return decision;
    }
    let mut run = Run { inputs, cache, probe, threads, reports: Vec::new() };

    // Accelerators in order. Against the processor with the same model, the lightest on disk that fits both (the
    // comparison holds for any model, the lightest probes fastest). When no model on disk fits the processor there is
    // nothing to compare with: the accelerator is measured against the latency target instead, and one that works but
    // misses the target is still better than no model at all.
    let mut chosen = None;
    let mut fallback = None;
    for gpu in usable.iter().copied().filter(|c| c.device.accelerator.is_gpu() && !c.on_disk.is_empty()) {
        let on_gpu = pick(&pool, &gpu.on_disk);
        if let Some(model) = on_gpu.iter().copied().filter(|m| cpu.on_disk.contains(&m.id)).min_by_key(|m| m.size_bytes) {
            let mut speeds = Vec::new();
            if let Some(t) = run.p95(model, cpu) {
                speeds.push(DeviceSpeed { device: Device::CPU, first_word_p95_ms: t });
            }
            if let Some(t) = run.p95(model, gpu) {
                speeds.push(DeviceSpeed { device: gpu.device, first_word_p95_ms: t });
            }
            if choose_device(&[gpu.device, Device::CPU], &speeds) == gpu.device {
                chosen = Some(gpu);
                break;
            }
            if speeds.iter().any(|s| s.device == gpu.device) {
                run.cache.mark_negative(&speed_key(inputs.hw, &model.id, gpu));
            }
        } else if let Some(model) = on_gpu.iter().copied().min_by_key(|m| m.size_bytes) {
            match run.p95(model, gpu) {
                Some(t) if t <= inputs.target_p95_ms => {
                    chosen = Some(gpu);
                    break;
                }
                Some(_) if fallback.is_none() => fallback = Some(gpu),
                _ => {}
            }
        }
    }
    let chosen = match chosen {
        Some(c) => c,
        None if !cpu.on_disk.is_empty() => cpu,
        None => match fallback {
            Some(c) => c,
            None => {
                decision.probes = std::mem::take(&mut run.reports);
                decision.problem = Some("no model on disk runs on any device of this machine: it fits only the cards, and none of them loaded it".into());
                return decision;
            }
        },
    };

    // Models on the chosen device from the largest, until one keeps up.
    let list = pick(&pool, &chosen.on_disk);
    let mut tested: Vec<(&Cand, f64)> = Vec::new();
    for m in &list {
        if let Some(t) = run.p95(m, chosen) {
            tested.push((m, t));
            if t <= inputs.target_p95_ms {
                break;
            }
        }
    }
    decision.probes = std::mem::take(&mut run.reports);
    let choice = tested.iter().find(|(_, t)| *t <= inputs.target_p95_ms).map(|(m, _)| (*m, true)).or_else(|| tested.last().map(|(m, _)| (*m, false)));
    match choice {
        Some((model, keeps_up)) => {
            let (bundle, _) = match_device(inputs.hw, chosen.device, inputs.bundles).expect("usable devices match");
            decision.device = Some(chosen.device);
            decision.accelerator = Some(chosen.device.accelerator);
            decision.llama_device = chosen.llama_device.clone();
            decision.lib = Some(bundle.lib.clone());
            decision.cudart = bundle.cudart.clone();
            decision.model = Some(model.id.clone());
            decision.keeps_up = keeps_up;
            if !keeps_up && !by_user {
                let below = FIRST_MODEL_LADDER.iter().position(|id| *id == model.id).map_or(0, |i| i + 1);
                decision.download_next =
                    FIRST_MODEL_LADDER[below..].iter().find(|id| chosen.candidates.iter().any(|c| c == *id) && !chosen.on_disk.iter().any(|c| c == *id)).map(|id| id.to_string());
            }
        }
        None => decision.problem = Some("no candidate model could be probed on the chosen device".into()),
    }
    decision
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_are_nearest_rank() {
        let v: Vec<f64> = (1..=20).map(f64::from).collect();
        assert_eq!(percentile(&v, 0.5), Some(10.0));
        assert_eq!(percentile(&v, 0.95), Some(19.0));
        assert_eq!(percentile(&v, 1.0), Some(20.0));
        assert_eq!(percentile(&[7.0], 0.95), Some(7.0));
        assert_eq!(percentile(&[], 0.5), None);
        let s = TypingStats::new(10, 3, 7, vec![30.0, 10.0, 20.0]);
        assert_eq!((s.first_word_p50_ms, s.first_word_p95_ms, s.first_word_max_ms, s.first_word_samples), (Some(20.0), Some(30.0), Some(30.0), 3));
    }

    #[test]
    fn engine_launch_lines_name_the_subcommand_the_device_and_only_a_catalog_model() {
        let devices = EngineLaunch::Devices { accelerator: Accelerator::Vulkan };
        assert_eq!(
            devices.log_line(),
            serde_json::json!({"event":"engine_launch","mode":"devices","accelerator":"Vulkan","device":null,"model":null})
        );
        let path = Path::new(r"C:\Users\someone\models\gemma.gguf");
        let lib = Path::new(r"C:\WritePilot\libs\cuda-13.4");
        let mut r = ProbeRequest {
            model_id: "gemma-4-e2b",
            prompt_format: PromptFormat::Turn,
            model_path: path,
            accelerator: Accelerator::Cuda,
            lib,
            cudart: None,
            device: "CUDA0",
            threads: 2,
            vram: None,
        };
        assert_eq!(
            EngineLaunch::speed_probe(&r).log_line(),
            serde_json::json!({"event":"engine_launch","mode":"speed_probe","accelerator":"Cuda","device":"CUDA0","model":"gemma-4-e2b","threads":2})
        );
        // the user's own file: its name stays out of the log, and no path of the request gets in
        r.model_id = "file:my private notes.gguf:123456";
        let line = EngineLaunch::speed_probe(&r).log_line();
        assert_eq!(line["model"], serde_json::Value::Null);
        let text = line.to_string();
        assert!(!text.contains("private") && !text.contains("someone") && !text.contains("libs"), "{text}");
        // the local log only: the technical reports do not carry these lines (the receiver's schema is unchanged)
        assert_eq!(crate::telemetry::event(&devices.log_line()), None);
        assert_eq!(crate::telemetry::event(&line), None);
        // the worker on a card runs at most GPU_THREADS, and the line says what it actually runs, not what was asked
        r.model_id = "gemma-4-e2b";
        r.threads = 8;
        assert_eq!(EngineLaunch::speed_probe(&r).log_line()["threads"], serde_json::json!(2));
        r.device = "cpu";
        assert_eq!(EngineLaunch::speed_probe(&r).log_line()["threads"], serde_json::json!(8));
    }

    #[test]
    fn a_worker_on_a_card_runs_at_most_gpu_threads() {
        assert_eq!(worker_threads("CUDA0", 8), 2);
        assert_eq!(worker_threads("Vulkan1", 8), 2);
        assert_eq!(worker_threads("CUDA0", 1), 1);
        assert_eq!(worker_threads("cpu", 8), 8);
        assert_eq!(worker_threads("CPU", 8), 8);
    }
}
