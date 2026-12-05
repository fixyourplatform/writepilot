//! The order of the first run with fake actions: the choice itself is the real `setup::decide` with a fake speed
//! probe, downloads and the disk are fakes.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use writepilot_core::catalog::{BundleKind, CatalogModel, ModelSource, library_bundle, model};
use writepilot_core::download::DownloadError;
use writepilot_core::fetch::{FetchError, FetchEvent, Item, Layout};
use writepilot_core::firstrun::{Actions, Control, End, FirstRun, Rate, Stage, State, TARGET_P95_MS, drive, status_line, tooltip};
use writepilot_core::hardware::{Cpu, Gpu, GpuKind, GpuVendor, Hardware, Memory, Power};
use writepilot_core::select::Accelerator;
use writepilot_core::settings::Language;
use writepilot_core::setup::{BundleProbe, Decision, Inputs, ProbeRequest, ProbedDevice, SpeedCache, TypingStats, UserChoice, decide};

const MIB: u64 = 1 << 20;
const NOW: u64 = 1_794_441_600;
const CUDA: Accelerator = Accelerator::Cuda;
const CPU: Accelerator = Accelerator::Cpu;

fn cpu(name: &str) -> Cpu {
    Cpu { name: name.into(), physical_cores: 8, performance_cores: None, logical_processors: 16 }
}

fn rtx5080_pc() -> Hardware {
    Hardware {
        cpu: cpu("Intel(R) Core(TM) Ultra 9 285K"),
        memory: Memory { total_bytes: 64 << 30, available_bytes: 30 << 30 },
        gpus: vec![Gpu {
            name: "NVIDIA GeForce RTX 5080".into(),
            vendor: GpuVendor::Nvidia,
            kind: GpuKind::Discrete,
            dedicated_memory_bytes: 16303 * MIB,
            shared_memory_bytes: 32 << 30,
            driver_version: "32.0.15.8180".into(),
            luid: Some(0x1_0002),
            dedicated_used_bytes: None,
        }],
        power: Power::Ac,
    }
}

/// No video card, `ram_gib` of memory.
fn laptop(ram_gib: u64) -> Hardware {
    Hardware { cpu: cpu("AMD Ryzen 5 5500U"), memory: Memory { total_bytes: ram_gib << 30, available_bytes: ram_gib << 29 }, gpus: vec![], power: Power::Battery }
}

fn dev(name: &str, description: &str, kind: &str, free_mib: u64) -> ProbedDevice {
    ProbedDevice { name: name.into(), description: description.into(), kind: kind.into(), free_bytes: free_mib * MIB, total_bytes: 16384 * MIB }
}

fn bundles(hw: &Hardware) -> Vec<BundleProbe> {
    let cpu_dev = dev("CPU", &hw.cpu.name, "cpu", 30000);
    let lib = |d: &str| PathBuf::from(format!(r"C:\WritePilot\libs\{d}"));
    let mut v = Vec::new();
    if !hw.gpus.is_empty() {
        v.push(BundleProbe {
            accelerator: CUDA,
            lib: lib("cuda-13.4"),
            cudart: Some(lib("cudart-13.4")),
            devices: vec![dev("CUDA0", "NVIDIA GeForce RTX 5080", "gpu", 14985), cpu_dev.clone()],
            failure: None,
        });
    }
    let mut vulkan = vec![cpu_dev.clone()];
    if !hw.gpus.is_empty() {
        vulkan.insert(0, dev("Vulkan0", "NVIDIA GeForce RTX 5080", "gpu", 15209));
    }
    v.push(BundleProbe { accelerator: Accelerator::Vulkan, lib: lib("vulkan"), cudart: None, devices: vulkan, failure: None });
    v.push(BundleProbe { accelerator: CPU, lib: lib("cpu"), cudart: None, devices: vec![cpu_dev], failure: None });
    v
}

fn layout() -> Layout {
    Layout { libs: PathBuf::from(r"C:\WritePilot\libs"), models: PathBuf::from(r"C:\Users\u\AppData\Local\app.writepilot\models") }
}

type Hook = Box<dyn FnMut(&str)>;

struct Fake {
    hw: Hardware,
    bundles: Result<Vec<BundleProbe>, String>,
    ready: HashSet<String>,
    p95: HashMap<(String, Accelerator), f64>,
    cache: SpeedCache,
    clock: Arc<AtomicU64>,
    /// Item name: how many fetches of it fail for good before one succeeds.
    fail: HashMap<String, u32>,
    /// Called before each item is fetched (the user acting during a download).
    hook: Option<Hook>,
    fetched: Vec<Vec<String>>,
    choices: Vec<Option<String>>,
    /// Free bytes on the disk of the models; `None`: Windows does not tell.
    free: Option<u64>,
}

impl Fake {
    fn new(hw: Hardware, table: &[(&str, Accelerator, f64)]) -> Fake {
        let bundles = Ok(bundles(&hw));
        let ready = [BundleKind::Cpu, BundleKind::Vulkan].iter().map(|k| library_bundle(*k).file.to_string()).collect();
        Fake {
            hw,
            bundles,
            ready,
            p95: table.iter().map(|&(m, a, t)| ((m.to_string(), a), t)).collect(),
            cache: SpeedCache::default(),
            clock: Arc::new(AtomicU64::new(0)),
            fail: HashMap::new(),
            hook: None,
            fetched: Vec::new(),
            choices: Vec::new(),
            free: None,
        }
    }

    fn flow(&self) -> FirstRun {
        let clock = self.clock.clone();
        FirstRun::new(layout(), Box::new(move || Duration::from_millis(clock.load(Ordering::Relaxed))))
    }

    fn fetched_models(&self) -> Vec<String> {
        self.fetched.iter().flatten().filter(|n| model(n).is_some()).cloned().collect()
    }
}

impl Actions for Fake {
    fn hardware(&mut self) -> Result<Hardware, String> {
        Ok(self.hw.clone())
    }

    fn is_ready(&mut self, item: &Item) -> bool {
        self.ready.contains(&item.name)
    }

    fn fetch(&mut self, items: &[Item], cancel: &AtomicBool, events: &mut dyn FnMut(FetchEvent)) -> Result<(), FetchError> {
        self.fetched.push(items.iter().map(|i| i.name.clone()).collect());
        let all_total: u64 = items.iter().map(|i| i.size).sum();
        let mut done = 0;
        for it in items {
            if let Some(hook) = self.hook.as_mut() {
                hook(&it.name);
            }
            if cancel.load(Ordering::Relaxed) {
                return Err(FetchError::Cancelled);
            }
            if let Some(n) = self.fail.get_mut(&it.name).filter(|n| **n > 0) {
                *n -= 1;
                events(FetchEvent::Progress { item: it.name.clone(), received: it.size / 2, total: it.size, all_received: done + it.size / 2, all_total });
                events(FetchEvent::Retrying { item: it.name.clone(), attempt: 1, pause_ms: 2000, reason: "connection reset".into() });
                let error = DownloadError::Interrupted { received: it.size / 2, reason: "connection reset".into() };
                return Err(FetchError::Download { item: it.name.clone(), attempts: 6, error });
            }
            for step in 1..=4u64 {
                self.clock.fetch_add(1000, Ordering::Relaxed);
                let received = it.size * step / 4;
                events(FetchEvent::Progress { item: it.name.clone(), received, total: it.size, all_received: done + received, all_total });
            }
            if matches!(it.kind, writepilot_core::fetch::ItemKind::Bundle { .. }) {
                events(FetchEvent::Unpacking { item: it.name.clone() });
            }
            self.ready.insert(it.name.clone());
            events(FetchEvent::Ready { item: it.name.clone() });
            done += it.size;
        }
        Ok(())
    }

    fn probe_bundles(&mut self) -> Result<Vec<BundleProbe>, String> {
        self.bundles.clone()
    }

    fn choose(&mut self, hw: &Hardware, bundles: &[BundleProbe], models: &[(&'static CatalogModel, PathBuf)], choice: Option<&UserChoice>) -> Result<Decision, String> {
        self.choices.push(choice.map(|c| match c {
            UserChoice::Catalog(m) => m.id.to_string(),
            UserChoice::File { path, .. } => path.display().to_string(),
        }));
        let inputs = Inputs { hw, bundles, models, target_p95_ms: TARGET_P95_MS, user_choice: choice, now_unix_s: NOW };
        let p95 = &self.p95;
        Ok(decide(&inputs, &mut self.cache, &mut |r: &ProbeRequest| match p95.get(&(r.model_id.to_string(), r.accelerator)) {
            Some(&t) => Ok(TypingStats::new(40, 10, 30, vec![t / 2.0, t])),
            None => Err(format!("{} does not load", r.model_id)),
        }))
    }

    fn speed_cache(&mut self) -> SpeedCache {
        self.cache.clone()
    }

    fn unix_now(&mut self) -> u64 {
        NOW
    }

    fn disk_free(&mut self, _dir: &Path) -> Option<u64> {
        self.free
    }
}

/// Runs once, collecting every published state.
fn run_once(fake: &mut Fake, flow: &mut FirstRun, source: Option<&ModelSource>) -> (End, Vec<State>) {
    let mut seen = Vec::new();
    let end = flow.run(fake, source, &AtomicBool::new(false), &mut |s: &State| seen.push(s.clone()));
    (end, seen)
}

/// The stages in order, repeats folded.
fn stages(seen: &[State]) -> Vec<Stage> {
    let mut v: Vec<Stage> = Vec::new();
    for s in seen {
        if v.last() != Some(&s.stage) {
            v.push(s.stage);
        }
    }
    v
}

fn row<'a>(s: &'a State, id: &str) -> &'a writepilot_core::firstrun::ModelRow {
    s.models.iter().find(|r| r.id == id).unwrap()
}

#[test]
fn rtx5080_pc_gets_e4b_with_cuda_bundles() {
    let mut fake = Fake::new(rtx5080_pc(), &[("gemma-4-e4b", CPU, 160.0), ("gemma-4-e4b", CUDA, 20.0)]);
    let mut flow = fake.flow();
    let (end, seen) = run_once(&mut fake, &mut flow, None);
    assert_eq!(end, End::Ready);
    use Stage::*;
    assert_eq!(stages(&seen), [Hardware, Libraries, Choice, Download, SpeedProbe, Ready]);
    // The processor and Vulkan bundles come with the installer; CUDA and its runtime are fetched.
    let cuda: Vec<String> = [BundleKind::Cuda, BundleKind::Cudart].iter().map(|k| library_bundle(*k).file.to_string()).collect();
    assert_eq!(fake.fetched, [cuda, vec!["gemma-4-e4b".to_string()]]);
    let s = &flow.state;
    assert_eq!((s.model.as_deref(), s.model_name.as_deref(), s.accelerator, s.keeps_up), (Some("gemma-4-e4b"), Some("Gemma 4 Instruct E4B"), Some(CUDA), Some(true)));
    assert_eq!(s.download_next, None);
    assert!(s.progress.is_none() && s.problem.is_none());
    // The model the program takes is the one it recommends, already while it downloads.
    assert_eq!(s.recommended.as_deref(), Some("gemma-4-e4b"));
    assert!(seen.iter().filter(|x| x.stage == Download).all(|x| x.recommended.as_deref() == Some("gemma-4-e4b")));
    let e4b = row(s, "gemma-4-e4b");
    assert!(e4b.on_disk && e4b.in_use && !e4b.selected && !e4b.downloading);
    assert_eq!((e4b.p95_ms, e4b.keeps_up), (Some(20.0), Some(true)));
    // All 24 models are listed (the first-model rule's and the catalog's), light first and lighter first in a group;
    // the light ones fit, the 30B one does not fit 15 GB of video memory but fits 60 GB of the processor's budget.
    assert_eq!(s.models.len(), 24);
    assert_eq!(s.models.iter().map(|r| r.id.as_str()).take(3).collect::<Vec<_>>(), ["gemma-3-270m", "qwen3-0.6b-base", "qwen3-0.6b"]);
    assert_eq!(row(s, "gemma-3-1b").fits, Some(true));
    assert_eq!(row(s, "qwen3-30b-a3b").fits, Some(true));
    assert_eq!(row(s, "qwen3-30b-a3b").p95_ms, None);
    // While the model was downloading: its row said so, the speed and the time left were measured.
    let during: Vec<&State> = seen.iter().filter(|x| x.stage == Download && x.progress.as_ref().is_some_and(|p| p.bytes_per_s.is_some())).collect();
    let last = during.last().unwrap();
    let p = last.progress.as_ref().unwrap();
    let size = model("gemma-4-e4b").unwrap().size_bytes;
    assert_eq!((p.item.as_str(), p.item_total, p.all_total), ("gemma-4-e4b", size, size));
    // 4 equal parts one second apart: a quarter of the file per second.
    let speed = p.bytes_per_s.unwrap();
    assert!((speed - (size / 4) as f64).abs() < 2.0, "{speed}");
    let mid = during.iter().find(|x| x.progress.as_ref().unwrap().all_received == size / 2).unwrap();
    assert!(row(mid, "gemma-4-e4b").downloading && !row(mid, "gemma-4-e4b").on_disk);
    // After the file arrived its row is on disk and no longer downloading.
    assert!(row(last, "gemma-4-e4b").on_disk && !row(last, "gemma-4-e4b").downloading);
    assert_eq!(mid.percent(), Some(50));
    assert_eq!(mid.icon_percent(), Some(50));
    let eta = mid.progress.as_ref().unwrap().eta_s.unwrap();
    assert!((eta - 2.0).abs() < 0.01, "{eta}");
    // The CUDA bundles were unpacked with the stage of the libraries.
    assert!(seen.iter().any(|x| x.stage == Libraries && x.progress.as_ref().is_some_and(|p| p.unpacking)));
    assert_eq!(status_line(s, Language::Ru), "Модель готова: Gemma 4 Instruct E4B");
    assert_eq!(status_line(mid, Language::Ru), "Загрузка модели: 50 %");
    assert_eq!(status_line(mid, Language::En), "Downloading the model: 50 %");
    assert_eq!(status_line(mid, Language::Zh), "正在下载模型：50%");
    assert_eq!(status_line(s, Language::Zh), "模型已就绪：Gemma 4 Instruct E4B");
}

#[test]
fn slow_machine_steps_down_and_downloads_the_lighter_model() {
    let mut fake = Fake::new(laptop(16), &[("gemma-4-e2b", CPU, 170.0), ("qwen3-1.7b", CPU, 120.0)]);
    let mut flow = fake.flow();
    let (end, seen) = run_once(&mut fake, &mut flow, None);
    assert_eq!(end, End::Ready);
    use Stage::*;
    assert_eq!(stages(&seen), [Hardware, Libraries, Choice, Download, SpeedProbe, Download, SpeedProbe, Ready]);
    // No CUDA on a machine without NVIDIA: only models are fetched.
    assert_eq!(fake.fetched, [vec!["gemma-4-e2b".to_string()], vec!["qwen3-1.7b".to_string()]]);
    // The step down was known before its download: the state said so.
    assert!(seen.iter().any(|x| x.stage == Download && x.download_next.as_deref() == Some("qwen3-1.7b") && x.keeps_up == Some(false)));
    let s = &flow.state;
    assert_eq!((s.model.as_deref(), s.keeps_up, s.accelerator), (Some("qwen3-1.7b"), Some(true), Some(CPU)));
    // The recommendation follows the probe: E2B first, Qwen 3 1.7B once E2B was measured too slow here.
    assert_eq!(seen.iter().find(|x| x.stage == Download).unwrap().recommended.as_deref(), Some("gemma-4-e2b"));
    assert_eq!(s.recommended.as_deref(), Some("qwen3-1.7b"));
    assert_eq!((row(s, "gemma-4-e2b").p95_ms, row(s, "gemma-4-e2b").keeps_up), (Some(170.0), Some(false)));
    assert_eq!((row(s, "qwen3-1.7b").p95_ms, row(s, "qwen3-1.7b").keeps_up), (Some(120.0), Some(true)));
    assert!(row(s, "gemma-4-e2b").on_disk && !row(s, "gemma-4-e2b").in_use);
    // The 30B model does not fit 12 GB, the E4B does (on the processor).
    assert_eq!(row(s, "qwen3-30b-a3b").fits, Some(false));
    assert_eq!(row(s, "gemma-4-e4b").fits, Some(true));
}

#[test]
fn even_the_lightest_model_too_slow_is_shown_as_not_keeping_up() {
    let table = [("gemma-4-e2b", CPU, 400.0), ("qwen3-1.7b", CPU, 300.0), ("gemma-3-1b", CPU, 200.0)];
    let mut fake = Fake::new(laptop(16), &table);
    let mut flow = fake.flow();
    let (end, _) = run_once(&mut fake, &mut flow, None);
    assert_eq!(end, End::Ready);
    assert_eq!(fake.fetched_models(), ["gemma-4-e2b", "qwen3-1.7b", "gemma-3-1b"]);
    let s = &flow.state;
    assert_eq!((s.model.as_deref(), s.keeps_up, s.download_next.as_deref()), (Some("gemma-3-1b"), Some(false), None));
    // Every model misses the target: the lightest one that fits stays recommended, as the program takes it.
    assert_eq!(s.recommended.as_deref(), Some("gemma-3-1b"));
    assert_eq!(status_line(s, Language::Ru), "Модель готова: Gemma 3 Instruct 1B (не успевает за набором)");
    assert_eq!(status_line(s, Language::En), "Model ready: Gemma 3 Instruct 1B (does not keep up with typing)");
}

#[test]
fn broken_download_is_an_error_and_resume_repeats_it() {
    let mut fake = Fake::new(rtx5080_pc(), &[("gemma-4-e4b", CPU, 160.0), ("gemma-4-e4b", CUDA, 20.0)]);
    fake.fail.insert("gemma-4-e4b".into(), 1);
    let control = Control::new(None, true, None);
    let mut flow = fake.flow();
    let mut seen: Vec<State> = Vec::new();
    drive(&mut flow, &mut fake, &control, &mut |s: &State| {
        seen.push(s.clone());
        match s.stage {
            Stage::Error => control.resume(),
            Stage::Ready => control.quit(),
            _ => {}
        }
    });
    use Stage::*;
    assert_eq!(stages(&seen), [Hardware, Libraries, Choice, Download, Error, Hardware, Libraries, Choice, Download, SpeedProbe, Ready]);
    let error = seen.iter().find(|x| x.stage == Error).unwrap();
    let problem = error.problem.as_deref().unwrap();
    assert!(problem.contains("gemma-4-e4b") && problem.contains("connection reset"), "{problem}");
    assert_eq!(status_line(error, Language::Ru), "Подсказок нет: модель не загружена");
    assert!(error.progress.is_none() && !row(error, "gemma-4-e4b").downloading);
    // The failed attempt was visible while the download ran.
    assert!(seen.iter().any(|x| x.retrying.as_ref().is_some_and(|r| r.item == "gemma-4-e4b" && r.attempt == 1)));
    // The CUDA bundles arrived the first time and are not fetched again.
    assert_eq!(fake.fetched.len(), 3);
    assert_eq!(fake.fetched_models(), ["gemma-4-e4b", "gemma-4-e4b"]);
    assert_eq!(flow.state.model.as_deref(), Some("gemma-4-e4b"));
    assert!(flow.state.problem.is_none());
}

#[test]
fn cancel_stops_the_download_and_resume_continues() {
    let mut fake = Fake::new(laptop(16), &[("gemma-4-e2b", CPU, 100.0)]);
    let control = Arc::new(Control::new(None, true, None));
    let c = control.clone();
    let mut first = true;
    fake.hook = Some(Box::new(move |item| {
        if item == "gemma-4-e2b" && std::mem::take(&mut first) {
            c.cancel();
        }
    }));
    let mut flow = fake.flow();
    let mut seen: Vec<State> = Vec::new();
    drive(&mut flow, &mut fake, &control, &mut |s: &State| {
        seen.push(s.clone());
        match s.stage {
            Stage::Cancelled => control.resume(),
            Stage::Ready => control.quit(),
            _ => {}
        }
    });
    use Stage::*;
    assert_eq!(stages(&seen), [Hardware, Libraries, Choice, Download, Cancelled, Hardware, Libraries, Choice, Download, SpeedProbe, Ready]);
    let cancelled = seen.iter().find(|x| x.stage == Cancelled).unwrap();
    assert!(cancelled.progress.is_none() && !row(cancelled, "gemma-4-e2b").downloading && cancelled.problem.is_none());
    assert_eq!(fake.fetched_models(), ["gemma-4-e2b", "gemma-4-e2b"]);
    assert_eq!(flow.state.model.as_deref(), Some("gemma-4-e2b"));
}

#[test]
fn choosing_another_model_during_the_download_restarts_with_it() {
    let table = [("gemma-4-e4b", CPU, 160.0), ("gemma-4-e4b", CUDA, 20.0), ("gemma-3-4b", CPU, 140.0), ("gemma-3-4b", CUDA, 25.0)];
    let mut fake = Fake::new(rtx5080_pc(), &table);
    let control = Arc::new(Control::new(None, true, None));
    let c = control.clone();
    fake.hook = Some(Box::new(move |item| {
        if item == "gemma-4-e4b" {
            c.choose(Some(ModelSource::Catalog { id: "gemma-3-4b".into() }));
            c.approve("gemma-3-4b");
        }
    }));
    let mut flow = fake.flow();
    let mut seen: Vec<State> = Vec::new();
    drive(&mut flow, &mut fake, &control, &mut |s: &State| {
        seen.push(s.clone());
        if s.stage == Stage::Ready {
            control.quit();
        }
    });
    use Stage::*;
    // The restart is not a cancel: the stage `cancelled` never shows.
    assert_eq!(stages(&seen), [Hardware, Libraries, Choice, Download, Hardware, Libraries, Choice, Download, SpeedProbe, Ready]);
    assert_eq!(fake.fetched_models(), ["gemma-4-e4b", "gemma-3-4b"]);
    assert_eq!(fake.choices.last().unwrap().as_deref(), Some("gemma-3-4b"));
    let s = &flow.state;
    assert_eq!((s.model.as_deref(), s.keeps_up, s.accelerator), (Some("gemma-3-4b"), Some(true), Some(CUDA)));
    let r = row(s, "gemma-3-4b");
    assert!(r.selected && r.in_use && r.on_disk);
    // The user's own choice does not hide the recommendation for this computer.
    assert_eq!(s.recommended.as_deref(), Some("gemma-4-e4b"));
    assert!(!row(s, "gemma-4-e4b").on_disk, "the cancelled download is not on disk");
    assert_eq!(control.source(), Some(ModelSource::Catalog { id: "gemma-3-4b".into() }));
}

#[test]
fn senior_model_that_does_not_fit_falls_back_to_the_first_model_rule() {
    let mut fake = Fake::new(laptop(16), &[("gemma-4-e2b", CPU, 120.0)]);
    let mut flow = fake.flow();
    let senior = ModelSource::Catalog { id: "qwen3-30b-a3b".into() };
    let (end, _) = run_once(&mut fake, &mut flow, Some(&senior));
    assert_eq!(end, End::Ready);
    let s = &flow.state;
    let problem = s.user_choice_problem.as_deref().unwrap();
    assert!(problem.contains("qwen3-30b-a3b"), "{problem}");
    assert_eq!(fake.fetched_models(), ["gemma-4-e2b"]);
    assert_eq!(s.model.as_deref(), Some("gemma-4-e2b"));
    let r = row(s, "qwen3-30b-a3b");
    assert!(r.selected && !r.in_use && !r.on_disk);
    assert_eq!(r.fits, Some(false));
}

#[test]
fn senior_model_that_fits_is_downloaded_when_the_user_chooses_it() {
    let mut fake = Fake::new(rtx5080_pc(), &[("qwen3-8b", CPU, 400.0), ("qwen3-8b", CUDA, 45.0)]);
    let mut flow = fake.flow();
    let (end, _) = run_once(&mut fake, &mut flow, Some(&ModelSource::Catalog { id: "qwen3-8b".into() }));
    assert_eq!(end, End::Ready);
    assert_eq!(fake.fetched_models(), ["qwen3-8b"]);
    assert_eq!((flow.state.model.as_deref(), flow.state.keeps_up, flow.state.user_choice_problem.as_deref()), (Some("qwen3-8b"), Some(true), None));
}

#[test]
fn own_gguf_file_is_used_without_a_download() {
    let dir = std::env::temp_dir().join(format!("writepilot-firstrun-own-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("own.gguf");
    std::fs::write(&path, b"GGUF\x03\0\0\0rest of the model").unwrap();
    let size = std::fs::metadata(&path).unwrap().len();
    let id = format!("file:own.gguf:{size}");
    let mut fake = Fake::new(laptop(16), &[(id.as_str(), CPU, 90.0)]);
    let mut flow = fake.flow();
    let source = ModelSource::UserFile { path: path.clone() };
    let (end, seen) = run_once(&mut fake, &mut flow, Some(&source));
    assert_eq!(end, End::Ready);
    use Stage::*;
    assert_eq!(stages(&seen), [Hardware, Libraries, SpeedProbe, Ready]);
    assert!(fake.fetched.is_empty());
    let s = &flow.state;
    assert_eq!((s.model.as_deref(), s.model_name.as_deref(), s.keeps_up), (Some(id.as_str()), Some("own.gguf"), Some(true)));
    let own = s.own_file.as_ref().unwrap();
    assert_eq!((own.name.as_str(), own.size_bytes, own.in_use, own.fits, own.p95_ms, own.keeps_up), ("own.gguf", size, true, Some(true), Some(90.0), Some(true)));
    assert!(s.models.iter().all(|r| !r.selected && !r.in_use));
    assert_eq!(status_line(s, Language::En), "Model ready: own.gguf");

    // A file that is not a GGUF model: the reason is shown and the program chooses by itself.
    let bad = dir.join("notes.gguf");
    std::fs::write(&bad, b"hello").unwrap();
    let mut fake = Fake::new(laptop(16), &[("gemma-4-e2b", CPU, 120.0)]);
    let mut flow = fake.flow();
    let (end, _) = run_once(&mut fake, &mut flow, Some(&ModelSource::UserFile { path: bad }));
    assert_eq!(end, End::Ready);
    let s = &flow.state;
    assert!(s.user_choice_problem.as_deref().unwrap().contains("not a GGUF"), "{:?}", s.user_choice_problem);
    assert_eq!(s.model.as_deref(), Some("gemma-4-e2b"));
    assert_eq!(s.own_file.as_ref().map(|o| (o.name.as_str(), o.fits)), Some(("notes.gguf", Some(false))));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn machine_where_no_model_fits_is_an_error() {
    let mut fake = Fake::new(laptop(4), &[]);
    let mut flow = fake.flow();
    let (end, seen) = run_once(&mut fake, &mut flow, None);
    assert_eq!(end, End::Failed);
    use Stage::*;
    assert_eq!(stages(&seen), [Hardware, Libraries, Choice, Error]);
    let s = &flow.state;
    assert_eq!(s.problem.as_deref(), Some("no model of the choice fits this machine"));
    assert!(fake.fetched.is_empty());
    assert!(s.models.iter().all(|r| r.fits == Some(false)));
    assert_eq!(s.model, None);
}

#[test]
fn missing_engine_is_an_error_with_its_reason() {
    let mut fake = Fake::new(laptop(16), &[]);
    fake.bundles = Err(r"writepilot-engine.exe is not next to writepilot.exe (C:\WritePilot\writepilot-engine.exe)".into());
    let mut flow = fake.flow();
    let (end, seen) = run_once(&mut fake, &mut flow, None);
    assert_eq!(end, End::Failed);
    assert_eq!(stages(&seen).last(), Some(&Stage::Error));
    assert!(flow.state.problem.as_deref().unwrap().contains("writepilot-engine.exe"));
    // Before the bundles were probed nothing is known about memory.
    assert!(flow.state.models.iter().all(|r| r.fits.is_none()));
}

#[test]
fn rate_uses_a_sliding_window() {
    let mut r = Rate::default();
    let s = Duration::from_secs;
    assert_eq!(r.push(s(0), 0), None);
    assert_eq!(r.push(Duration::from_millis(400), 400), None, "under half a second");
    assert_eq!(r.push(s(1), 1000), Some(1000.0));
    // Speed changes: after the window only the new speed counts.
    for t in 2..=6 {
        r.push(s(t), 1000 + (t - 1) * 3000);
    }
    let v = r.push(s(7), 1000 + 6 * 3000).unwrap();
    assert!((v - 3000.0).abs() < 1e-9, "{v}");
    // A new download starts from zero: no negative speed.
    assert_eq!(r.push(s(8), 0), None);
    assert_eq!(r.push(s(9), 500), Some(500.0));
}

#[test]
fn status_lines_for_every_stage() {
    let mut s = State::new();
    let cases: [(Stage, &str, &str); 6] = [
        (Stage::Hardware, "Определение компьютера…", "Detecting this computer…"),
        (Stage::Libraries, "Проверка библиотек…", "Checking libraries…"),
        (Stage::Choice, "Выбор модели…", "Choosing a model…"),
        (Stage::SpeedProbe, "Проба скорости модели…", "Measuring the model speed…"),
        (Stage::Cancelled, "Подсказок нет: модель не загружена", "No suggestions: the model is not loaded"),
        (Stage::Download, "Загрузка модели…", "Downloading the model…"),
    ];
    for (stage, ru, en) in cases {
        s.stage = stage;
        assert_eq!((status_line(&s, Language::Ru).as_str(), status_line(&s, Language::En).as_str()), (ru, en));
    }
    s.progress = Some(writepilot_core::firstrun::Progress {
        item: "cuda.zip".into(),
        item_received: 1,
        item_total: 3,
        all_received: 1,
        all_total: 3,
        bytes_per_s: None,
        eta_s: None,
        unpacking: false,
    });
    s.stage = Stage::Libraries;
    assert_eq!(status_line(&s, Language::Ru), "Загрузка библиотек: 33 %");
    assert_eq!(tooltip(&s, Language::En), "WritePilot\nDownloading libraries: 33 %");
    s.stage = Stage::Ready;
    assert_eq!(s.icon_percent(), None, "no percent on the icon outside a download");
}

#[test]
fn state_serializes_with_the_frontend_names() {
    let mut fake = Fake::new(laptop(16), &[("gemma-4-e2b", CPU, 120.0)]);
    fake.free = Some(50 << 30);
    let mut flow = fake.flow();
    run_once(&mut fake, &mut flow, None);
    let v = serde_json::to_value(&flow.state).unwrap();
    assert_eq!(v["stage"], "ready");
    assert_eq!(v["accelerator"], "Cpu");
    assert_eq!(v["target_p95_ms"], 150.0);
    let first = &v["models"][0];
    let keys: Vec<&str> = first.as_object().unwrap().keys().map(String::as_str).collect();
    let mut keys = keys;
    keys.sort();
    assert_eq!(keys, ["downloading", "fits", "group", "id", "in_table", "in_use", "keeps_up", "name", "on_disk", "p95_ms", "selected", "size_bytes"]);
    assert_eq!(first["group"], "Light");
    // the rows of the recommendation table and the free space of the models folder go to the window
    let table: Vec<&str> = v["models"].as_array().unwrap().iter().filter(|m| m["in_table"] == true).map(|m| m["id"].as_str().unwrap()).collect();
    let mut table = table;
    table.sort();
    assert_eq!(table, ["gemma-3-1b", "gemma-4-e2b", "gemma-4-e4b", "qwen3-1.7b"]);
    assert_eq!(v["disk_free_bytes"], 53_687_091_200u64);
    let mut top: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    top.sort();
    assert_eq!(
        top,
        [
            "accelerator",
            "disk",
            "disk_free_bytes",
            "download_next",
            "hardware",
            "keeps_up",
            "model",
            "model_name",
            "models",
            "own_file",
            "pending",
            "problem",
            "progress",
            "recommended",
            "retrying",
            "stage",
            "switch_offer",
            "target_p95_ms",
            "user_choice_problem"
        ]
    );
}

// Free disk space. Literal sizes: the catalog sizes plus the headroom of 1 GiB.
const HEADROOM: u64 = writepilot_core::recommend::DISK_HEADROOM_BYTES;

fn size(id: &str) -> u64 {
    model(id).unwrap().size_bytes
}

#[test]
fn enough_disk_downloads_the_recommended_model() {
    let mut fake = Fake::new(rtx5080_pc(), &[("gemma-4-e4b", CUDA, 20.0), ("gemma-4-e4b", CPU, 160.0)]);
    fake.free = Some(100 << 30);
    let mut flow = fake.flow();
    let (end, _) = run_once(&mut fake, &mut flow, None);
    assert_eq!(end, End::Ready);
    assert_eq!(fake.fetched_models(), ["gemma-4-e4b"]);
    assert_eq!(flow.state.disk, None);
}

#[test]
fn the_recommended_model_short_of_disk_gives_way_to_the_next_lighter_that_fits() {
    let mut fake = Fake::new(rtx5080_pc(), &[("gemma-4-e2b", CUDA, 15.0), ("gemma-4-e2b", CPU, 120.0)]);
    let free = size("gemma-4-e2b") + HEADROOM + 5;
    fake.free = Some(free);
    let mut flow = fake.flow();
    let (end, seen) = run_once(&mut fake, &mut flow, None);
    assert_eq!(end, End::Ready);
    assert_eq!(fake.fetched_models(), ["gemma-4-e2b"]);
    let s = &flow.state;
    assert_eq!(s.model.as_deref(), Some("gemma-4-e2b"));
    // still recommended: the bigger model, with the reason it was not taken
    assert_eq!(s.recommended.as_deref(), Some("gemma-4-e4b"));
    let d = s.disk.clone().unwrap();
    assert_eq!((d.model.as_str(), d.taken.as_deref(), d.free_bytes, d.need_bytes), ("gemma-4-e4b", Some("gemma-4-e2b"), free, size("gemma-4-e4b") + HEADROOM));
    // the note is there already while the lighter model downloads
    assert!(seen.iter().any(|x| x.stage == Stage::Download && x.disk.as_ref().is_some_and(|d| d.taken.as_deref() == Some("gemma-4-e2b"))));
}

#[test]
fn no_model_fits_the_disk_nothing_is_downloaded() {
    let mut fake = Fake::new(rtx5080_pc(), &[]);
    fake.free = Some(500 << 20);
    let mut flow = fake.flow();
    let (end, _) = run_once(&mut fake, &mut flow, None);
    assert_eq!(end, End::Failed);
    assert!(fake.fetched_models().is_empty());
    let s = &flow.state;
    assert_eq!(s.stage, Stage::Error);
    assert_eq!(s.disk.as_ref().map(|d| (d.model.as_str(), d.taken.clone())), Some(("gemma-4-e4b", None)));
    assert!(s.problem.as_deref().unwrap().starts_with("not enough free disk space for gemma-4-e4b"), "{:?}", s.problem);
}

#[test]
fn exactly_the_needed_free_space_is_enough_one_byte_less_is_not() {
    let mut fake = Fake::new(rtx5080_pc(), &[("gemma-4-e4b", CUDA, 20.0), ("gemma-4-e4b", CPU, 160.0)]);
    fake.free = Some(size("gemma-4-e4b") + HEADROOM);
    let mut flow = fake.flow();
    run_once(&mut fake, &mut flow, None);
    assert_eq!(fake.fetched_models(), ["gemma-4-e4b"]);
    assert_eq!(flow.state.disk, None);

    let mut fake = Fake::new(rtx5080_pc(), &[("gemma-4-e2b", CUDA, 15.0), ("gemma-4-e2b", CPU, 120.0)]);
    fake.free = Some(size("gemma-4-e4b") + HEADROOM - 1);
    let mut flow = fake.flow();
    run_once(&mut fake, &mut flow, None);
    assert_eq!(fake.fetched_models(), ["gemma-4-e2b"]);
}

#[test]
fn the_users_model_short_of_disk_is_not_replaced_and_not_downloaded() {
    let mut fake = Fake::new(rtx5080_pc(), &[]);
    fake.free = Some(size("qwen3-8b") + HEADROOM - 1);
    let mut flow = fake.flow();
    let chosen = ModelSource::Catalog { id: "qwen3-8b".into() };
    let (end, _) = run_once(&mut fake, &mut flow, Some(&chosen));
    assert_eq!(end, End::Failed);
    assert!(fake.fetched_models().is_empty());
    let d = flow.state.disk.clone().unwrap();
    assert_eq!((d.model.as_str(), d.taken), ("qwen3-8b", None));
}

// The first download by the button.

/// Drives until the first run stops at a stage in `until`, then quits.
fn drive_until(fake: &mut Fake, control: &Control, until: &[Stage]) -> (FirstRun, Vec<State>) {
    let mut flow = fake.flow();
    let mut seen: Vec<State> = Vec::new();
    drive(&mut flow, fake, control, &mut |s: &State| {
        seen.push(s.clone());
        if until.contains(&s.stage) {
            control.quit();
        }
    });
    (flow, seen)
}

#[test]
fn without_the_button_no_model_is_downloaded() {
    let mut fake = Fake::new(rtx5080_pc(), &[("gemma-4-e4b", CUDA, 20.0), ("gemma-4-e4b", CPU, 160.0)]);
    let control = Control::new(None, false, None);
    let (flow, seen) = drive_until(&mut fake, &control, &[Stage::NotDownloaded, Stage::Download, Stage::Ready]);
    assert!(fake.fetched_models().is_empty());
    assert!(!seen.iter().any(|s| s.stage == Stage::Download));
    let s = &flow.state;
    assert_eq!((s.stage, s.pending.as_deref(), s.recommended.as_deref()), (Stage::NotDownloaded, Some("gemma-4-e4b"), Some("gemma-4-e4b")));
    assert_eq!(status_line(s, Language::Ru), "WritePilot не может дописывать текст: модель не скачана");
    assert_eq!(status_line(s, Language::En), "WritePilot can't complete text: the model is not downloaded");
}

#[test]
fn the_button_starts_the_download() {
    let mut fake = Fake::new(rtx5080_pc(), &[("gemma-4-e4b", CUDA, 20.0), ("gemma-4-e4b", CPU, 160.0)]);
    let control = Control::new(None, false, None);
    let mut flow = fake.flow();
    let mut pressed = false;
    drive(&mut flow, &mut fake, &control, &mut |s: &State| {
        if s.stage == Stage::NotDownloaded && !pressed {
            pressed = true;
            control.allow_download();
        }
        if s.stage == Stage::Ready || s.stage == Stage::Error {
            control.quit();
        }
    });
    assert!(pressed);
    assert_eq!(fake.fetched_models(), ["gemma-4-e4b"]);
    assert_eq!((flow.state.stage, flow.state.model.as_deref(), flow.state.pending.as_deref()), (Stage::Ready, Some("gemma-4-e4b"), None));
}

#[test]
fn before_the_button_the_pending_model_already_fits_the_disk() {
    let mut fake = Fake::new(rtx5080_pc(), &[]);
    fake.free = Some(size("gemma-4-e2b") + HEADROOM);
    let control = Control::new(None, false, None);
    let (flow, _) = drive_until(&mut fake, &control, &[Stage::NotDownloaded, Stage::Download, Stage::Error]);
    assert!(fake.fetched_models().is_empty());
    let s = &flow.state;
    assert_eq!((s.stage, s.pending.as_deref()), (Stage::NotDownloaded, Some("gemma-4-e2b")));
    assert_eq!(s.disk.as_ref().and_then(|d| d.taken.as_deref()), Some("gemma-4-e2b"));
}

#[test]
fn a_model_chosen_in_the_list_waits_for_its_button() {
    let mut fake = Fake::new(rtx5080_pc(), &[("gemma-3-4b", CUDA, 25.0), ("gemma-3-4b", CPU, 140.0)]);
    let control = Control::new(Some(ModelSource::Catalog { id: "gemma-3-4b".into() }), true, None);
    let (flow, _) = drive_until(&mut fake, &control, &[Stage::NotDownloaded, Stage::Ready, Stage::Error, Stage::Download]);
    assert!(fake.fetched_models().is_empty());
    let s = &flow.state;
    assert_eq!((s.stage, s.pending.as_deref()), (Stage::NotDownloaded, Some("gemma-3-4b")));
    assert!(row(s, "gemma-3-4b").selected);
}

#[test]
fn while_the_chosen_model_waits_the_model_on_disk_runs() {
    let mut fake = Fake::new(rtx5080_pc(), &[("gemma-4-e4b", CUDA, 20.0), ("gemma-4-e4b", CPU, 160.0)]);
    fake.ready.insert("gemma-4-e4b".into());
    let control = Control::new(Some(ModelSource::Catalog { id: "qwen3-4b".into() }), true, None);
    let (flow, _) = drive_until(&mut fake, &control, &[Stage::NotDownloaded, Stage::Ready, Stage::Error, Stage::Download]);
    assert!(fake.fetched_models().is_empty());
    let s = &flow.state;
    assert_eq!((s.stage, s.model.as_deref(), s.pending.as_deref()), (Stage::Ready, Some("gemma-4-e4b"), Some("qwen3-4b")));
    assert!(row(s, "qwen3-4b").selected && !row(s, "qwen3-4b").in_use && row(s, "gemma-4-e4b").in_use);
}

#[test]
fn the_button_of_the_chosen_model_downloads_it() {
    let mut fake = Fake::new(rtx5080_pc(), &[("gemma-3-4b", CUDA, 25.0), ("gemma-3-4b", CPU, 140.0)]);
    let control = Control::new(Some(ModelSource::Catalog { id: "gemma-3-4b".into() }), false, None);
    let mut flow = fake.flow();
    let mut pressed = false;
    drive(&mut flow, &mut fake, &control, &mut |s: &State| {
        if s.stage == Stage::NotDownloaded && !pressed {
            pressed = true;
            control.approve("gemma-3-4b");
        }
        if s.stage == Stage::Ready || s.stage == Stage::Error {
            control.quit();
        }
    });
    assert_eq!(fake.fetched_models(), ["gemma-3-4b"]);
    assert_eq!((flow.state.model.as_deref(), flow.state.pending.as_deref()), (Some("gemma-3-4b"), None));
}

#[test]
fn a_new_choice_shows_in_the_rows_with_the_first_state_of_the_run() {
    let mut fake = Fake::new(rtx5080_pc(), &[("gemma-3-4b", CUDA, 25.0), ("gemma-3-4b", CPU, 140.0)]);
    let mut flow = fake.flow();
    let chosen = ModelSource::Catalog { id: "gemma-3-4b".into() };
    let (_, seen) = run_once(&mut fake, &mut flow, Some(&chosen));
    assert_eq!(seen[0].stage, Stage::Hardware);
    assert!(row(&seen[0], "gemma-3-4b").selected);
}

#[test]
fn the_chosen_model_asked_for_before_a_restart_downloads_without_the_program_button() {
    // The settings keep the user's model and its button (download_model) but not «Download the model» of the program.
    let mut fake = Fake::new(rtx5080_pc(), &[("gemma-3-1b", CUDA, 10.0), ("gemma-3-1b", CPU, 60.0)]);
    let control = Control::new(Some(ModelSource::Catalog { id: "gemma-3-1b".into() }), false, Some("gemma-3-1b".into()));
    let (flow, _) = drive_until(&mut fake, &control, &[Stage::NotDownloaded, Stage::Ready, Stage::Error]);
    assert_eq!(fake.fetched_models(), ["gemma-3-1b"]);
    assert_eq!((flow.state.stage, flow.state.model.as_deref()), (Stage::Ready, Some("gemma-3-1b")));
}
