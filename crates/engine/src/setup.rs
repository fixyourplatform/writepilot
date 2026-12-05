//! The choice on this machine: detect the hardware, probe every llama.cpp bundle on
//! disk, list the catalog models on disk, and let `writepilot_core::setup::decide` choose, with the typing probe of
//! [`crate::probe`] as its speed probe and the speed cache in the state directory.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use writepilot_core::catalog::{BundleKind, CatalogModel, MODELS, library_bundle};
use writepilot_core::hardware::Hardware;
use writepilot_core::select::Accelerator;
use writepilot_core::setup::{BundleProbe, Decision, EngineLaunch, Inputs, ProbeRequest, SpeedCache, TypingStats, decide};
pub use writepilot_core::setup::UserChoice;

use crate::client::{ClientConfig, Launch};
use crate::probe::{self, PROBE_TEXTS};

/// File of the speed cache in the state directory.
pub const SPEED_CACHE_FILE: &str = "speed-probes.json";

#[derive(Debug, Clone)]
pub struct SetupOptions {
    /// `writepilot-engine.exe` (the bundle probes and the workers run it).
    pub exe: PathBuf,
    /// Directory with the unpacked bundles (`cpu`, `vulkan`, `cuda-13.4`, `cudart-13.4`).
    pub libs: PathBuf,
    /// Directory with model files under their catalog names.
    pub models: PathBuf,
    /// State directory: the speed cache lives here.
    pub state: PathBuf,
    /// Worst 5 % of the time to the first word a model must meet, milliseconds.
    pub target_p95_ms: f64,
    /// The model chosen in the settings; `None` lets the first-model rule choose.
    pub user_choice: Option<UserChoice>,
    pub bundle_timeout: Duration,
    pub ready_timeout: Duration,
    pub key_timeout: Duration,
}

impl SetupOptions {
    pub fn new(exe: PathBuf, libs: PathBuf, models: PathBuf, state: PathBuf, target_p95_ms: f64) -> SetupOptions {
        SetupOptions {
            exe,
            libs,
            models,
            state,
            target_p95_ms,
            user_choice: None,
            bundle_timeout: probe::BUNDLE_PROBE_TIMEOUT,
            ready_timeout: probe::READY_TIMEOUT,
            key_timeout: probe::KEY_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SetupReport {
    pub hardware: Hardware,
    pub bundles: Vec<BundleProbe>,
    pub models_on_disk: Vec<String>,
    pub decision: Decision,
}

/// Probes every bundle present under `libs`, best accelerator first. CUDA is probed with the CUDA runtime directory
/// when it is there (without it CUDA cannot load, and the probe says so). `on_launch` hears of every engine start
/// just before it.
pub fn probe_bundles(exe: &Path, libs: &Path, timeout: Duration, on_launch: &mut dyn FnMut(EngineLaunch<'_>)) -> Vec<BundleProbe> {
    let cudart = libs.join(library_bundle(BundleKind::Cudart).dir);
    let cudart = cudart.is_dir().then_some(cudart);
    [(BundleKind::Cuda, Accelerator::Cuda), (BundleKind::Vulkan, Accelerator::Vulkan), (BundleKind::Cpu, Accelerator::Cpu)]
        .into_iter()
        .filter_map(|(kind, accelerator)| {
            let dir = libs.join(library_bundle(kind).dir);
            dir.is_dir().then(|| {
                let rt = if accelerator == Accelerator::Cuda { cudart.as_deref() } else { None };
                on_launch(EngineLaunch::Devices { accelerator });
                probe::probe_bundle(exe, accelerator, &dir, rt, timeout)
            })
        })
        .collect()
}

/// Catalog models in `dir` under their file names and with their catalog size (the sha256 is the fetcher's check).
pub fn models_on_disk(dir: &Path) -> Vec<(&'static CatalogModel, PathBuf)> {
    MODELS
        .iter()
        .filter_map(|m| {
            let p = dir.join(m.hf_file);
            std::fs::metadata(&p).ok().filter(|md| md.is_file() && md.len() == m.size_bytes).map(|_| (m, p))
        })
        .collect()
}

/// The speed probe of the choice: [`PROBE_TEXTS`] typed through a worker on the requested device.
pub fn speed_probe(exe: &Path, r: &ProbeRequest, ready_timeout: Duration, key_timeout: Duration) -> Result<TypingStats, String> {
    let launch = Launch { accelerator: r.accelerator, lib: r.lib.to_path_buf(), cudart: r.cudart.map(Path::to_path_buf), device: r.device.to_string(), vram: r.vram };
    let mut cfg = ClientConfig::new(exe.to_path_buf(), r.model_path.to_path_buf(), r.prompt_format, vec![launch]);
    cfg.threads = r.threads;
    probe::typing_probe(cfg, &PROBE_TEXTS, ready_timeout, key_timeout).map(|p| p.stats)
}

/// Runs [`decide`] with the engine's speed probe and the cache file in `state`; the cache is saved afterwards.
/// `on_launch` hears of every worker started for a speed probe just before it; a cached result starts
/// none.
pub fn choose(
    opts: &SetupOptions,
    hw: &Hardware,
    bundles: &[BundleProbe],
    models: &[(&'static CatalogModel, PathBuf)],
    on_launch: &mut dyn FnMut(EngineLaunch<'_>),
) -> Result<Decision, String> {
    let cache_path = opts.state.join(SPEED_CACHE_FILE);
    let mut cache = SpeedCache::load(&cache_path);
    let now_unix_s = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let inputs = Inputs { hw, bundles, models, target_p95_ms: opts.target_p95_ms, user_choice: opts.user_choice.as_ref(), now_unix_s };
    let decision = decide(&inputs, &mut cache, &mut |r| {
        on_launch(EngineLaunch::speed_probe(r));
        speed_probe(&opts.exe, r, opts.ready_timeout, opts.key_timeout)
    });
    cache.save(&cache_path).map_err(|e| format!("cannot save {}: {e}", cache_path.display()))?;
    Ok(decision)
}

/// Everything at once: hardware, bundle probes, models on disk, the choice. The report lists every probe, so the
/// starts are not reported one by one.
pub fn run(opts: &SetupOptions) -> Result<SetupReport, String> {
    let hardware = crate::hardware::detect()?;
    let bundles = probe_bundles(&opts.exe, &opts.libs, opts.bundle_timeout, &mut |_| ());
    let models = models_on_disk(&opts.models);
    let decision = choose(opts, &hardware, &bundles, &models, &mut |_| ())?;
    Ok(SetupReport { hardware, bundles, models_on_disk: models.iter().map(|(m, _)| m.id.to_string()).collect(), decision })
}
