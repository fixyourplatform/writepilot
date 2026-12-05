//! The choice on a machine with a fake speed probe: device matching, accelerator against the processor, model by the
//! latency target, the speed cache and its key.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

use writepilot_core::catalog::{CatalogModel, PromptFormat, model};
use writepilot_core::hardware::{Cpu, Gpu, GpuKind, GpuVendor, Hardware, Memory, Power};
use writepilot_core::select::{Accelerator, Device};
use writepilot_core::setup::{
    BundleProbe, Decision, Inputs, NEGATIVE_RESULT_TTL_S, POSITIVE_RESULT_TTL_S, ProbeRequest, ProbedDevice, SpeedCache, TypingStats, UserChoice, VramNeed, cpu_threads,
    decide, match_device,
};

const MIB: u64 = 1 << 20;
/// The clock of the tests: 2026-11-12 00:00 UTC.
const NOW: u64 = 1_794_441_600;
const DAY: u64 = 24 * 3600;

fn rtx5080_pc(driver: &str) -> Hardware {
    Hardware {
        cpu: Cpu { name: "Intel(R) Core(TM) Ultra 9 285K".into(), physical_cores: 24, performance_cores: Some(8), logical_processors: 24 },
        memory: Memory { total_bytes: 64 << 30, available_bytes: 30 << 30 },
        gpus: vec![
            Gpu {
                name: "Intel(R) Graphics".into(),
                vendor: GpuVendor::Intel,
                kind: GpuKind::Integrated,
                dedicated_memory_bytes: 128 * MIB,
                shared_memory_bytes: 32 << 30,
                driver_version: "32.0.101.6913".into(),
                luid: Some(0x1_0001),
                dedicated_used_bytes: None,
            },
            Gpu {
                name: "NVIDIA GeForce RTX 5080".into(),
                vendor: GpuVendor::Nvidia,
                kind: GpuKind::Discrete,
                dedicated_memory_bytes: 16303 * MIB,
                shared_memory_bytes: 32 << 30,
                driver_version: driver.into(),
                luid: Some(0x1_0002),
                dedicated_used_bytes: None,
            },
        ],
        power: Power::Ac,
    }
}

fn dev(name: &str, description: &str, kind: &str, free_mib: u64) -> ProbedDevice {
    ProbedDevice { name: name.into(), description: description.into(), kind: kind.into(), free_bytes: free_mib * MIB, total_bytes: 16384 * MIB }
}

fn cpu_dev() -> ProbedDevice {
    dev("CPU", "Intel(R) Core(TM) Ultra 9 285K", "cpu", 30000)
}

/// The bundle probes measured on a machine with an RTX 5080.
fn rtx5080_bundles(cuda_ok: bool) -> Vec<BundleProbe> {
    let lib = |d: &str| PathBuf::from(format!(r"D:\llama\{d}"));
    vec![
        BundleProbe {
            accelerator: Accelerator::Cuda,
            lib: lib("cuda-13.4"),
            cudart: Some(lib("cudart-13.4")),
            devices: if cuda_ok { vec![dev("CUDA0", "NVIDIA GeForce RTX 5080", "gpu", 14985), cpu_dev()] } else { vec![cpu_dev()] },
            failure: (!cuda_ok).then(|| "no CUDA device: ggml-cuda.dll: The specified module could not be found. (0x8007007E)".into()),
        },
        BundleProbe {
            accelerator: Accelerator::Vulkan,
            lib: lib("vulkan"),
            cudart: None,
            devices: vec![dev("Vulkan0", "Intel(R) Graphics", "igpu", 37040), dev("Vulkan1", "NVIDIA GeForce RTX 5080", "gpu", 15209), cpu_dev()],
            failure: None,
        },
        BundleProbe { accelerator: Accelerator::Cpu, lib: lib("cpu"), cudart: None, devices: vec![cpu_dev()], failure: None },
    ]
}

fn on_disk(ids: &[&str]) -> Vec<(&'static CatalogModel, PathBuf)> {
    ids.iter().map(|id| (model(id).unwrap(), PathBuf::from(format!(r"D:\models\{id}.gguf")))).collect()
}

/// A fake probe: worst 5 % per (model, accelerator); counts calls; a missing entry is a failed load.
struct Fake {
    p95: HashMap<(String, Accelerator), f64>,
    calls: RefCell<Vec<(String, Accelerator, String, i32)>>,
    requests: RefCell<Vec<(String, PromptFormat, Option<VramNeed>)>>,
}

impl Fake {
    fn new(table: &[(&'static str, Accelerator, f64)]) -> Fake {
        Fake { p95: table.iter().map(|&(m, a, t)| ((m.to_string(), a), t)).collect(), calls: RefCell::new(Vec::new()), requests: RefCell::new(Vec::new()) }
    }

    fn run(&self, inputs: &Inputs, cache: &mut SpeedCache) -> Decision {
        decide(inputs, cache, &mut |r: &ProbeRequest| {
            self.calls.borrow_mut().push((r.model_id.to_string(), r.accelerator, r.device.to_string(), r.threads));
            self.requests.borrow_mut().push((r.model_id.to_string(), r.prompt_format, r.vram));
            match self.p95.get(&(r.model_id.to_string(), r.accelerator)) {
                Some(&t) => Ok(TypingStats::new(40, 10, 30, vec![t / 2.0, t])),
                None => Err(format!("{} does not load", r.model_id)),
            }
        })
    }

    fn take(&self) -> Vec<(String, Accelerator, String, i32)> {
        std::mem::take(&mut self.calls.borrow_mut())
    }
}

const CUDA: Accelerator = Accelerator::Cuda;
const VULKAN: Accelerator = Accelerator::Vulkan;
const CPU: Accelerator = Accelerator::Cpu;

#[test]
fn devices_are_matched_by_name_and_backend() {
    let hw = rtx5080_pc("32.0.15.8180");
    let b = rtx5080_bundles(true);
    let (probe, d) = match_device(&hw, Device { accelerator: VULKAN, gpu: Some(1) }, &b).unwrap();
    assert_eq!((probe.lib.clone(), d.unwrap().name.as_str()), (PathBuf::from(r"D:\llama\vulkan"), "Vulkan1"));
    assert_eq!(match_device(&hw, Device { accelerator: CUDA, gpu: Some(1) }, &b).unwrap().1.unwrap().name, "CUDA0");
    assert_eq!(match_device(&hw, Device::CPU, &b).unwrap().1, None);
    // Without the CUDA runtime the bundle's reason is the device's reason.
    let err = match_device(&hw, Device { accelerator: CUDA, gpu: Some(1) }, &rtx5080_bundles(false)).unwrap_err();
    assert!(err.contains("0x8007007E"), "{err}");
    // A name that differs and one discrete device of the backend: that one. Two discrete, none matching: an error.
    let mut b2 = rtx5080_bundles(true);
    b2[1].devices = vec![dev("Vulkan0", "AMD Radeon RX 7600 (RADV NAVI33)", "gpu", 7000), cpu_dev()];
    let mut hw2 = hw.clone();
    hw2.gpus[1].name = "AMD Radeon RX 7600".into();
    assert_eq!(match_device(&hw2, Device { accelerator: VULKAN, gpu: Some(1) }, &b2).unwrap().1.unwrap().name, "Vulkan0");
    b2[1].devices.push(dev("Vulkan1", "AMD Radeon RX 7700", "gpu", 7000));
    assert!(match_device(&hw2, Device { accelerator: VULKAN, gpu: Some(1) }, &b2).unwrap_err().contains("no single Vulkan device"));
    // No bundle for the accelerator at all.
    assert!(match_device(&hw, Device { accelerator: CUDA, gpu: Some(1) }, &b[1..]).unwrap_err().contains("no CUDA"));
}

#[test]
fn threads_are_performance_cores_at_most_eight() {
    let mut hw = rtx5080_pc("1");
    assert_eq!(cpu_threads(&hw), 8);
    hw.cpu.performance_cores = Some(6);
    assert_eq!(cpu_threads(&hw), 6);
    hw.cpu.performance_cores = None;
    hw.cpu.physical_cores = 4;
    hw.cpu.logical_processors = 8;
    assert_eq!(cpu_threads(&hw), 4, "physical, not logical");
    hw.cpu.physical_cores = 16;
    assert_eq!(cpu_threads(&hw), 8);
}

#[test]
fn cuda_wins_and_the_largest_model_that_keeps_up_is_taken() {
    let hw = rtx5080_pc("32.0.15.8180");
    let bundles = rtx5080_bundles(true);
    let models = on_disk(&["gemma-4-e4b", "gemma-4-e2b", "qwen3-1.7b"]);
    let inputs = Inputs { hw: &hw, bundles: &bundles, models: &models, target_p95_ms: 40.0, user_choice: None, now_unix_s: NOW };
    let fake = Fake::new(&[
        ("qwen3-1.7b", CPU, 90.0),
        ("qwen3-1.7b", CUDA, 9.0),
        ("gemma-4-e4b", CUDA, 27.6),
        ("gemma-4-e2b", CUDA, 14.7),
    ]);
    let mut cache = SpeedCache::default();
    let d = fake.run(&inputs, &mut cache);
    assert_eq!((d.accelerator, d.llama_device.as_deref(), d.model.as_deref(), d.keeps_up), (Some(CUDA), Some("CUDA0"), Some("gemma-4-e4b"), true));
    assert_eq!(d.lib, Some(PathBuf::from(r"D:\llama\cuda-13.4")));
    assert_eq!(d.cudart, Some(PathBuf::from(r"D:\llama\cudart-13.4")));
    assert_eq!(d.threads, 8);
    // Device comparison with the lightest model on both, then models from the largest; E4B keeps up, E2B not probed.
    assert_eq!(
        fake.take(),
        [
            ("qwen3-1.7b".to_string(), CPU, "cpu".to_string(), 8),
            ("qwen3-1.7b".to_string(), CUDA, "CUDA0".to_string(), 8),
            ("gemma-4-e4b".to_string(), CUDA, "CUDA0".to_string(), 8),
        ]
    );
    assert_eq!(d.checks.iter().map(|c| c.llama_device.clone()).collect::<Vec<_>>(), [Some("CUDA0".into()), Some("Vulkan1".into()), Some("cpu".into())]);
    assert_eq!(d.checks[0].on_disk, ["gemma-4-e4b", "gemma-4-e2b", "qwen3-1.7b"]);
    assert_eq!(d.probes.len(), 3);
}

#[test]
fn nobody_keeps_up_takes_the_lightest_and_says_so() {
    let hw = rtx5080_pc("32.0.15.8180");
    let bundles = rtx5080_bundles(true);
    let models = on_disk(&["gemma-4-e2b", "qwen3-1.7b"]);
    let inputs = Inputs { hw: &hw, bundles: &bundles, models: &models, target_p95_ms: 1.0, user_choice: None, now_unix_s: NOW };
    let fake = Fake::new(&[("qwen3-1.7b", CPU, 90.0), ("qwen3-1.7b", CUDA, 9.0), ("gemma-4-e2b", CUDA, 14.7)]);
    let d = fake.run(&inputs, &mut SpeedCache::default());
    assert_eq!((d.model.as_deref(), d.keeps_up, d.accelerator), (Some("qwen3-1.7b"), false, Some(CUDA)));
    // The step down of the first-model rule names the lighter model to download.
    assert_eq!(d.download_next.as_deref(), Some("gemma-3-1b"));
    let d = Fake::new(&[("qwen3-1.7b", CPU, 90.0), ("qwen3-1.7b", CUDA, 9.0), ("gemma-4-e2b", CUDA, 14.7)])
        .run(&Inputs { target_p95_ms: 10_000.0, ..inputs }, &mut SpeedCache::default());
    assert_eq!((d.model.as_deref(), d.keeps_up), (Some("gemma-4-e2b"), true));
}

#[test]
fn accelerator_slower_than_the_processor_is_not_taken() {
    let hw = rtx5080_pc("32.0.15.8180");
    let bundles = rtx5080_bundles(false);
    let models = on_disk(&["qwen3-1.7b"]);
    let inputs = Inputs { hw: &hw, bundles: &bundles, models: &models, target_p95_ms: 150.0, user_choice: None, now_unix_s: NOW };
    // CUDA has no runtime; Vulkan is the "40 times slower" day of the measurements.
    let fake = Fake::new(&[("qwen3-1.7b", CPU, 120.0), ("qwen3-1.7b", VULKAN, 640.0)]);
    let d = fake.run(&inputs, &mut SpeedCache::default());
    assert_eq!((d.accelerator, d.llama_device.as_deref(), d.model.as_deref(), d.keeps_up), (Some(CPU), Some("cpu"), Some("qwen3-1.7b"), true));
    assert!(d.checks[0].skipped.as_deref().is_some_and(|r| r.contains("0x8007007E")), "{:?}", d.checks[0]);
    assert_eq!(fake.take().iter().map(|c| c.1).collect::<Vec<_>>(), [CPU, VULKAN]);
    // A worker that fails to load on an accelerator is reported and passed over.
    let fake = Fake::new(&[("qwen3-1.7b", CPU, 120.0)]);
    let d = fake.run(&inputs, &mut SpeedCache::default());
    assert_eq!(d.accelerator, Some(CPU));
    assert!(d.probes.iter().any(|p| p.accelerator == VULKAN && p.failure.as_deref() == Some("qwen3-1.7b does not load")));
}

#[test]
fn cached_results_are_reused_until_the_driver_changes() {
    let models = on_disk(&["gemma-4-e2b", "qwen3-1.7b"]);
    let bundles = rtx5080_bundles(true);
    let table = [("qwen3-1.7b", CPU, 90.0), ("qwen3-1.7b", CUDA, 9.0), ("gemma-4-e2b", CUDA, 14.7)];
    let dir = std::env::temp_dir().join(format!("wp-core-setup-cache-{}", std::process::id()));
    let state = dir.join("speed.json");
    let _ = std::fs::remove_dir_all(&dir);

    let hw = rtx5080_pc("32.0.15.8180");
    let inputs = Inputs { hw: &hw, bundles: &bundles, models: &models, target_p95_ms: 40.0, user_choice: None, now_unix_s: NOW };
    let fake = Fake::new(&table);
    let mut cache = SpeedCache::load(&state);
    assert!(cache.records.is_empty());
    let first = fake.run(&inputs, &mut cache);
    assert_eq!(fake.take().len(), 3);
    cache.save(&state).unwrap();

    // Same key, loaded from the file: nothing measured again, same choice.
    let mut cache = SpeedCache::load(&state);
    assert_eq!(cache.records.len(), 3);
    let second = fake.run(&inputs, &mut cache);
    assert!(fake.take().is_empty(), "probe ran again with the same key");
    assert_eq!((second.model.clone(), second.accelerator), (first.model.clone(), first.accelerator));
    assert!(second.probes.iter().all(|p| p.cached));

    // New card driver: the card is probed again, the processor result still holds.
    let hw2 = rtx5080_pc("32.0.15.9000");
    let inputs2 = Inputs { hw: &hw2, ..inputs };
    let third = fake.run(&inputs2, &mut cache);
    let calls = fake.take();
    assert_eq!(calls.iter().map(|c| (c.0.as_str(), c.1)).collect::<Vec<_>>(), [("qwen3-1.7b", CUDA), ("gemma-4-e2b", CUDA)]);
    assert_eq!(third.model, first.model);
    assert!(cache.records.iter().any(|r| r.key.driver_version == "32.0.15.9000"));
    assert!(cache.records.iter().all(|r| r.key.llama_release == "b12110"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn nothing_on_disk_names_what_to_download_first() {
    let hw = rtx5080_pc("32.0.15.8180");
    let bundles = rtx5080_bundles(true);
    let inputs = Inputs { hw: &hw, bundles: &bundles, models: &[], target_p95_ms: 40.0, user_choice: None, now_unix_s: NOW };
    let fake = Fake::new(&[]);
    let d = fake.run(&inputs, &mut SpeedCache::default());
    assert!(fake.take().is_empty());
    assert_eq!(d.model, None);
    // 14985 MiB free on CUDA0, a discrete card that holds Gemma 4 E4B with both contexts: E4B by the first-model
    // rule, not the largest catalog model that fits (Qwen 3 8B, which does not even fit a smaller machine's processor).
    assert_eq!(d.download_first.as_deref(), Some("gemma-4-e4b"));
    assert!(d.problem.as_deref().is_some_and(|p| p.contains("on disk")));

    // Without a usable processor bundle nothing can run.
    let mut broken = rtx5080_bundles(true);
    broken[2].failure = Some("timed out after 20 s".into());
    let d = fake.run(&Inputs { bundles: &broken, models: &on_disk(&["qwen3-1.7b"]), ..inputs }, &mut SpeedCache::default());
    assert_eq!(d.model, None);
    assert!(d.problem.as_deref().is_some_and(|p| p.contains("timed out")), "{:?}", d.problem);
}

/// A machine with `ram_gib` of memory, a hybrid-less processor and the given cards.
fn machine(ram_gib: u64, gpus: Vec<Gpu>) -> Hardware {
    Hardware {
        cpu: Cpu { name: "Test CPU".into(), physical_cores: 6, performance_cores: None, logical_processors: 12 },
        memory: Memory { total_bytes: ram_gib << 30, available_bytes: ram_gib << 29 },
        gpus,
        power: Power::Ac,
    }
}

fn card(name: &str, vendor: GpuVendor, kind: GpuKind, mib: u64, luid: u64) -> Gpu {
    Gpu {
        name: name.into(),
        vendor,
        kind,
        dedicated_memory_bytes: mib * MIB,
        shared_memory_bytes: 8 << 30,
        driver_version: "32.0.15.7000".into(),
        luid: Some(luid),
        dedicated_used_bytes: None,
    }
}

/// CUDA (when `cuda` names a card), Vulkan with the same card and the processor bundle.
fn bundles_for(cuda: Option<(&str, u64)>, vulkan: &[(&str, &str, &str, u64)]) -> Vec<BundleProbe> {
    let lib = |d: &str| PathBuf::from(format!(r"C:\wp\{d}"));
    let mut v = Vec::new();
    if let Some((name, free)) = cuda {
        v.push(BundleProbe { accelerator: CUDA, lib: lib("cuda"), cudart: Some(lib("cudart")), devices: vec![dev("CUDA0", name, "gpu", free), cpu_dev()], failure: None });
    }
    let mut vk: Vec<ProbedDevice> = vulkan.iter().map(|&(n, d, k, f)| dev(n, d, k, f)).collect();
    vk.push(cpu_dev());
    v.push(BundleProbe { accelerator: VULKAN, lib: lib("vulkan"), cudart: None, devices: vk, failure: None });
    v.push(BundleProbe { accelerator: CPU, lib: lib("cpu"), cudart: None, devices: vec![cpu_dev()], failure: None });
    v
}

#[test]
fn eight_gb_of_memory_and_an_eight_gb_card() {
    // The case: Qwen 3 8B was downloaded first; it does not fit the processor, so the comparison
    // found no common model and the choice ended without a model.
    let hw = machine(8, vec![card("NVIDIA GeForce RTX 4060", GpuVendor::Nvidia, GpuKind::Discrete, 8188, 7)]);
    let bundles = bundles_for(Some(("NVIDIA GeForce RTX 4060", 7600)), &[("Vulkan0", "NVIDIA GeForce RTX 4060", "gpu", 7600)]);
    let inputs = Inputs { hw: &hw, bundles: &bundles, models: &[], target_p95_ms: 150.0, user_choice: None, now_unix_s: NOW };
    let d = Fake::new(&[]).run(&inputs, &mut SpeedCache::default());
    assert_eq!(d.download_first.as_deref(), Some("gemma-4-e4b"));
    assert_eq!(d.model, None);

    // E4B downloaded: it fits the card only, so the card is measured against the latency target.
    let models = on_disk(&["gemma-4-e4b"]);
    let inputs = Inputs { models: &models, ..inputs };
    let fake = Fake::new(&[("gemma-4-e4b", CUDA, 41.0)]);
    let d = fake.run(&inputs, &mut SpeedCache::default());
    assert_eq!((d.accelerator, d.model.as_deref(), d.keeps_up, d.problem.as_deref()), (Some(CUDA), Some("gemma-4-e4b"), true, None));
    assert_eq!(fake.take().iter().map(|c| (c.0.as_str(), c.1)).collect::<Vec<_>>(), [("gemma-4-e4b", CUDA)]);
    assert!(d.checks[2].on_disk.is_empty(), "E4B does not fit 4 GiB of the processor: {:?}", d.checks[2]);
    // The probe request carries what must be free on the card before the worker starts.
    let need = fake.requests.borrow()[0].2.unwrap();
    assert_eq!(need, VramNeed { luid: 7, total_bytes: 8188 * MIB, need_bytes: (3800 + 672 + 512) * MIB });

    // A card that works but misses the target is still taken (nothing else runs here), marked as not keeping up, and
    // the next lighter model of the rule is named for download.
    let d = Fake::new(&[("gemma-4-e4b", CUDA, 400.0)]).run(&inputs, &mut SpeedCache::default());
    assert_eq!((d.accelerator, d.model.as_deref(), d.keeps_up), (Some(CUDA), Some("gemma-4-e4b"), false));
    assert_eq!(d.download_next.as_deref(), Some("gemma-4-e2b"));
    assert_eq!(d.problem, None);

    // Neither CUDA nor Vulkan loads it: the reason says so instead of "no candidate".
    let d = Fake::new(&[]).run(&inputs, &mut SpeedCache::default());
    assert_eq!(d.model, None);
    assert!(d.problem.as_deref().is_some_and(|p| p.contains("none of them loaded it")), "{:?}", d.problem);
}

#[test]
fn integrated_graphics_only_and_eight_gb() {
    let hw = machine(8, vec![card("Intel(R) Iris(R) Xe Graphics", GpuVendor::Intel, GpuKind::Integrated, 128, 3)]);
    let bundles = bundles_for(None, &[("Vulkan0", "Intel(R) Iris(R) Xe Graphics", "igpu", 3900)]);
    let inputs = Inputs { hw: &hw, bundles: &bundles, models: &[], target_p95_ms: 150.0, user_choice: None, now_unix_s: NOW };
    let d = Fake::new(&[]).run(&inputs, &mut SpeedCache::default());
    assert_eq!(d.download_first.as_deref(), Some("gemma-4-e2b"));
    // E2B does not keep up on this processor: step down to Qwen 3 1.7B.
    let models = on_disk(&["gemma-4-e2b"]);
    let d = Fake::new(&[("gemma-4-e2b", CPU, 213.0)]).run(&Inputs { models: &models, ..inputs }, &mut SpeedCache::default());
    assert_eq!((d.accelerator, d.model.as_deref(), d.keeps_up, d.download_next.as_deref()), (Some(CPU), Some("gemma-4-e2b"), false, Some("qwen3-1.7b")));
    // 7 GiB: E2B (3319 MiB) does not fit 3 GiB, Gemma 3 1B does; Qwen 3 1.7B is not a first model.
    let small = machine(7, hw.gpus.clone());
    let d = Fake::new(&[]).run(&Inputs { hw: &small, ..inputs }, &mut SpeedCache::default());
    assert_eq!(d.download_first.as_deref(), Some("gemma-3-1b"));
    // Models outside the rule on disk are not taken by themselves.
    let other = on_disk(&["qwen3-4b"]);
    let d = Fake::new(&[("qwen3-4b", CPU, 90.0)]).run(&Inputs { models: &other, ..inputs }, &mut SpeedCache::default());
    assert_eq!((d.model, d.download_first.as_deref()), (None, Some("gemma-4-e2b")));
}

#[test]
fn user_model_that_fits_only_the_card() {
    let dir = std::env::temp_dir();
    let path = dir.join("my-model.gguf");
    let hw = machine(8, vec![card("NVIDIA GeForce RTX 4080", GpuVendor::Nvidia, GpuKind::Discrete, 16376, 9)]);
    let bundles = bundles_for(Some(("NVIDIA GeForce RTX 4080", 15000)), &[("Vulkan0", "NVIDIA GeForce RTX 4080", "gpu", 15000)]);
    let models = on_disk(&["gemma-4-e2b"]);
    let choice = UserChoice::File { path: path.clone(), size_bytes: 6_000_000_000, prompt_format: PromptFormat::Raw };
    let inputs = Inputs { hw: &hw, bundles: &bundles, models: &models, target_p95_ms: 150.0, user_choice: Some(&choice), now_unix_s: NOW };
    let id = "file:my-model.gguf:6000000000";
    let fake = Fake::new(&[(id, CUDA, 60.0), ("gemma-4-e2b", CUDA, 10.0), ("gemma-4-e2b", CPU, 120.0)]);
    let d = fake.run(&inputs, &mut SpeedCache::default());
    assert_eq!((d.accelerator, d.model.as_deref(), d.keeps_up, d.user_choice_problem.as_deref()), (Some(CUDA), Some(id), true, None), "{d:#?}");
    // Only the user's model was probed, with its own prompt format.
    assert_eq!(fake.requests.borrow().iter().map(|r| (r.0.as_str(), r.1)).collect::<Vec<_>>(), [(id, PromptFormat::Raw)]);
    // A catalog model the user chose and that is not on disk is the one to download.
    let qwen8 = UserChoice::Catalog(model("qwen3-8b").unwrap());
    let d = Fake::new(&[]).run(&Inputs { user_choice: Some(&qwen8), models: &[], ..inputs }, &mut SpeedCache::default());
    assert_eq!(d.download_first.as_deref(), Some("qwen3-8b"));
}

#[test]
fn user_model_that_fits_nowhere() {
    let hw = machine(16, vec![card("NVIDIA GeForce RTX 4060", GpuVendor::Nvidia, GpuKind::Discrete, 8188, 7)]);
    let bundles = bundles_for(Some(("NVIDIA GeForce RTX 4060", 7600)), &[("Vulkan0", "NVIDIA GeForce RTX 4060", "gpu", 7600)]);
    let big = UserChoice::Catalog(model("qwen3-30b-a3b").unwrap());
    let inputs = Inputs { hw: &hw, bundles: &bundles, models: &on_disk(&["qwen3-30b-a3b"]), target_p95_ms: 150.0, user_choice: Some(&big), now_unix_s: NOW };
    let d = Fake::new(&[]).run(&inputs, &mut SpeedCache::default());
    assert_eq!(d.model, None);
    let why = d.user_choice_problem.clone().unwrap();
    assert!(why.contains("qwen3-30b-a3b needs about") && why.contains("12288 MiB"), "{why}");
    // The rule's model is on disk: the choice falls back to it and still says why the chosen one is not used.
    let models = on_disk(&["qwen3-30b-a3b", "gemma-4-e2b"]);
    let d = Fake::new(&[("gemma-4-e2b", CPU, 120.0), ("gemma-4-e2b", CUDA, 12.0)]).run(&Inputs { models: &models, ..inputs }, &mut SpeedCache::default());
    assert_eq!((d.model.as_deref(), d.accelerator, d.user_choice_problem), (Some("gemma-4-e2b"), Some(CUDA), Some(why)));
}

#[test]
fn two_identical_cards_are_not_refused() {
    let gpus = vec![
        card("NVIDIA GeForce RTX 3090", GpuVendor::Nvidia, GpuKind::Discrete, 24576, 1),
        card("NVIDIA GeForce RTX 3090", GpuVendor::Nvidia, GpuKind::Discrete, 24576, 2),
    ];
    let hw = machine(32, gpus);
    let b = bundles_for(None, &[("Vulkan0", "NVIDIA GeForce RTX 3090", "gpu", 23000), ("Vulkan1", "NVIDIA GeForce RTX 3090", "gpu", 23000)]);
    assert_eq!(match_device(&hw, Device { accelerator: VULKAN, gpu: Some(0) }, &b).unwrap().1.unwrap().name, "Vulkan0");
    assert_eq!(match_device(&hw, Device { accelerator: VULKAN, gpu: Some(1) }, &b).unwrap().1.unwrap().name, "Vulkan1");
    let models = on_disk(&["gemma-4-e2b"]);
    let inputs = Inputs { hw: &hw, bundles: &b, models: &models, target_p95_ms: 150.0, user_choice: None, now_unix_s: NOW };
    let d = Fake::new(&[("gemma-4-e2b", CPU, 120.0), ("gemma-4-e2b", VULKAN, 15.0)]).run(&inputs, &mut SpeedCache::default());
    assert_eq!(d.accelerator, Some(VULKAN));
}

#[test]
fn speed_results_expire() {
    let hw = rtx5080_pc("32.0.15.8180");
    let bundles = rtx5080_bundles(false);
    let models = on_disk(&["qwen3-1.7b"]);
    let table = [("qwen3-1.7b", CPU, 120.0), ("qwen3-1.7b", VULKAN, 640.0)];
    let inputs = Inputs { hw: &hw, bundles: &bundles, models: &models, target_p95_ms: 150.0, user_choice: None, now_unix_s: NOW };
    let fake = Fake::new(&table);
    let mut cache = SpeedCache::default();
    assert_eq!(fake.run(&inputs, &mut cache).accelerator, Some(CPU));
    assert_eq!(fake.take().len(), 2);
    // The processor kept up (positive), the card lost to it (negative).
    let positive: Vec<(Accelerator, bool)> = cache.records.iter().map(|r| (if r.key.device.starts_with("Cpu") { CPU } else { VULKAN }, r.positive)).collect();
    assert_eq!(positive, [(CPU, true), (VULKAN, false)]);
    // Within a day nothing is measured again.
    fake.run(&Inputs { now_unix_s: NOW + NEGATIVE_RESULT_TTL_S, ..inputs }, &mut cache);
    assert!(fake.take().is_empty());
    // After a day the card is measured again (the slow run may have been another program's load), the processor not.
    fake.run(&Inputs { now_unix_s: NOW + 2 * DAY, ..inputs }, &mut cache);
    assert_eq!(fake.take().iter().map(|c| c.1).collect::<Vec<_>>(), [VULKAN]);
    // After 30 days the positive result is measured again too; a clock set back is not trusted either.
    fake.run(&Inputs { now_unix_s: NOW + 2 * DAY + POSITIVE_RESULT_TTL_S + 1, ..inputs }, &mut cache);
    assert_eq!(fake.take().iter().map(|c| c.1).collect::<Vec<_>>(), [CPU, VULKAN]);
    fake.run(&Inputs { now_unix_s: NOW, ..inputs }, &mut cache);
    assert_eq!(fake.take().len(), 2);
}

#[test]
fn video_memory_used_by_other_programs_moves_the_choice_to_the_processor() {
    // Another program's model holding 15.6 GB of the RTX 5080: the bundle probe still sees 14985 MiB free.
    let mut hw = rtx5080_pc("32.0.15.8180");
    hw.gpus[1].dedicated_used_bytes = Some(15_900 * MIB);
    let bundles = rtx5080_bundles(true);
    let models = on_disk(&["gemma-4-e2b", "qwen3-1.7b"]);
    let inputs = Inputs { hw: &hw, bundles: &bundles, models: &models, target_p95_ms: 150.0, user_choice: None, now_unix_s: NOW };
    let fake = Fake::new(&[("gemma-4-e2b", CPU, 132.0), ("qwen3-1.7b", CPU, 90.0), ("qwen3-1.7b", CUDA, 9.0), ("gemma-4-e2b", CUDA, 14.0)]);
    let d = fake.run(&inputs, &mut SpeedCache::default());
    assert_eq!((d.accelerator, d.model.as_deref(), d.keeps_up), (Some(CPU), Some("gemma-4-e2b"), true));
    let reason = d.checks[0].skipped.clone().unwrap();
    assert!(reason.contains("15900 MiB of 16303 MiB video memory in use by all programs"), "{reason}");
    assert_eq!(d.checks[0].system_used_bytes, Some(15_900 * MIB));
    assert!(fake.take().iter().all(|c| c.1 == CPU), "no worker is started on the full card");
    // With the card free again, the system figure caps the probe's figure only from above.
    let mut free = hw.clone();
    free.gpus[1].dedicated_used_bytes = Some(300 * MIB);
    let d = Fake::new(&[]).run(&Inputs { hw: &free, models: &[], ..inputs }, &mut SpeedCache::default());
    assert_eq!(d.checks[0].budget_bytes, (14985 - 512) * MIB);
    // The check before every launch.
    let need = VramNeed { luid: 2, total_bytes: 16303 * MIB, need_bytes: 3394 * MIB };
    assert!(need.check(12_000 * MIB).is_ok());
    let err = need.check(15_900 * MIB).unwrap_err();
    assert!(err.contains("needs 3394 MiB") && err.contains("403 MiB free"), "{err}");
}
