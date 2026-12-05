//! On real hardware: hardware detection, bundle probes, the typing probe and the choice with its speed cache.
//! Paths as in tests/engine.rs (WRITEPILOT_LLAMA_DIR is the processor bundle, its parent holds the other bundles;
//! WRITEPILOT_TEST_MODEL is Qwen3 0.6B, its directory holds the catalog models). GPU work is kept short: one small
//! model, the CUDA bundle only.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use writepilot_core::catalog::{PromptFormat, model};
use writepilot_core::hardware::GpuVendor;
use writepilot_core::select::Accelerator;
use writepilot_core::setup::{BundleProbe, cpu_threads};
use writepilot_core::supervisor::EngineState;
use writepilot_engine::client::{Client, ClientConfig, Launch};
use writepilot_engine::probe::{
    BUNDLE_PROBE_TIMEOUT, CancelAt, KEY_TIMEOUT, PROBE_TEXTS, READY_TIMEOUT, RewriteLoad, probe_bundle, rewrite_run, run_with_timeout, type_paced, type_text,
    type_text_after, typing_probe, wait_ready,
};
use writepilot_engine::{hardware, process, setup};

static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn existing(var: &str, default: &str) -> PathBuf {
    let p = std::path::absolute(std::env::var(var).unwrap_or_else(|_| default.to_string())).unwrap();
    assert!(p.exists(), "required file missing: {} (set {var})", p.display());
    p
}

fn cpu_lib() -> PathBuf {
    existing("WRITEPILOT_LLAMA_DIR", concat!(env!("CARGO_MANIFEST_DIR"), r"\..\..\..\writepilot-data\llama\b12110\cpu"))
}

fn libs() -> PathBuf {
    cpu_lib().parent().unwrap().to_path_buf()
}

fn qwen06() -> PathBuf {
    existing("WRITEPILOT_TEST_MODEL", concat!(env!("CARGO_MANIFEST_DIR"), r"\..\..\..\writepilot-data\models\Qwen3-0.6B-Q8_0.gguf"))
}

fn models_dir() -> PathBuf {
    qwen06().parent().unwrap().to_path_buf()
}

fn exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_writepilot-engine"))
}

fn temp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("wp-engine-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn is_driver_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 4 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) && v != "0.0.0.0"
}

#[test]
fn hardware_numbers_are_consistent() {
    let hw = hardware::detect().unwrap();
    let c = &hw.cpu;
    assert!(!c.name.is_empty() && c.name != "unknown processor", "{c:?}");
    assert!(c.physical_cores >= 1 && c.physical_cores <= c.logical_processors, "{c:?}");
    if let Some(p) = c.performance_cores {
        assert!(p >= 1 && p < c.physical_cores, "performance cores of a hybrid processor are a strict subset: {c:?}");
    }
    let threads = cpu_threads(&hw);
    assert!(threads >= 1 && threads <= 8 && threads as u32 <= c.physical_cores, "{threads} for {c:?}");
    assert!(hw.memory.total_bytes > 0 && hw.memory.available_bytes > 0 && hw.memory.available_bytes <= hw.memory.total_bytes, "{:?}", hw.memory);
    for g in &hw.gpus {
        assert!(!g.name.is_empty(), "{g:?}");
        assert!(!g.name.contains("Microsoft Basic Render"), "the software adapter is not a card: {g:?}");
        assert!(is_driver_version(&g.driver_version), "{g:?}");
        assert!(g.dedicated_memory_bytes + g.shared_memory_bytes > 0, "{g:?}");
    }
    // One card is listed once: no unknown-kind entry that repeats a card of known kind.
    for g in hw.gpus.iter().filter(|g| g.kind == writepilot_core::hardware::GpuKind::Unknown) {
        assert!(
            !hw.gpus.iter().any(|o| o.kind != g.kind && o.name == g.name && o.dedicated_memory_bytes == g.dedicated_memory_bytes),
            "card listed twice: {:?}",
            hw.gpus
        );
    }
    // The same through the executable.
    let out = Command::new(exe()).arg("hardware").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["cpu"]["name"], c.name.as_str(), "{v}");
    assert_eq!(v["gpus"].as_array().map(Vec::len), Some(hw.gpus.len()), "{v}");
}

#[test]
fn bundle_probes_name_their_reasons() {
    let _g = lock();
    let empty = temp("no-libs");
    let p = probe_bundle(&exe(), Accelerator::Vulkan, &empty, None, BUNDLE_PROBE_TIMEOUT);
    assert!(p.devices.is_empty(), "{p:?}");
    assert!(p.failure.as_deref().is_some_and(|f| f.contains(&*empty.to_string_lossy())), "the reason names the directory: {p:?}");

    let cpu = probe_bundle(&exe(), Accelerator::Cpu, &cpu_lib(), None, BUNDLE_PROBE_TIMEOUT);
    assert_eq!(cpu.failure, None, "{cpu:?}");
    assert!(cpu.devices.iter().any(|d| d.kind == "cpu" && d.total_bytes > 0), "{cpu:?}");

    // A process that hangs (ping for 30 s stands in for a hung driver) is killed at the limit, not waited for.
    let t = Instant::now();
    let mut cmd = Command::new("ping");
    cmd.args(["-n", "30", "127.0.0.1"]);
    let hung = run_with_timeout(cmd, Duration::from_millis(500));
    assert!(hung.as_ref().err().is_some_and(|f| f.contains("did not finish within 500 ms")), "{hung:?}");
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());

    let cuda = libs().join("cuda-13.4");
    assert!(cuda.is_dir(), "{} missing", cuda.display());
    let no_rt = probe_bundle(&exe(), Accelerator::Cuda, &cuda, None, BUNDLE_PROBE_TIMEOUT);
    assert!(!no_rt.devices.iter().any(|d| d.name.starts_with("CUDA")), "{no_rt:?}");
    let reason = no_rt.failure.clone().unwrap_or_default();
    assert!(reason.contains("ggml-cuda.dll does not load"), "{reason}");

    let hw = hardware::detect().unwrap();
    if hw.gpus.iter().any(|g| g.vendor == GpuVendor::Nvidia) {
        let with_rt = probe_bundle(&exe(), Accelerator::Cuda, &cuda, Some(&libs().join("cudart-13.4")), BUNDLE_PROBE_TIMEOUT);
        assert_eq!(with_rt.failure, None, "{with_rt:?}");
        let dev = with_rt.devices.iter().find(|d| d.name == "CUDA0").expect("CUDA0 with the runtime");
        assert!(dev.free_bytes > 0 && dev.free_bytes <= dev.total_bytes, "{dev:?}");
    }
}

fn cpu_config(model: &Path, format: PromptFormat) -> ClientConfig {
    let launch = Launch { accelerator: Accelerator::Cpu, lib: cpu_lib(), cudart: None, device: "cpu".into(), vram: None };
    let mut cfg = ClientConfig::new(exe(), model.to_path_buf(), format, vec![launch]);
    cfg.threads = 4;
    cfg
}

#[test]
fn typing_probe_on_the_processor() {
    let _g = lock();
    // The status during start-up: starting (later "loading"), not ready and not failed, with its time.
    let client = Client::start(cpu_config(&qwen06(), PromptFormat::Raw)).unwrap();
    let st = client.status();
    assert!(matches!(st.state, EngineState::Starting { .. }), "{:?}", st.state);
    let started_at = st.since;
    let ready = wait_ready(&client, READY_TIMEOUT).unwrap();
    let st = client.status();
    assert!(matches!(st.state, EngineState::Ready { .. }), "{:?}", st.state);
    assert!(st.since > started_at && !st.loading);
    assert!(ready.prompt_tokens_per_s > 0.0, "{ready:?}");

    let run = type_text(&client, PROBE_TEXTS[0], KEY_TIMEOUT).unwrap();
    assert_eq!(run.keys as usize, PROBE_TEXTS[0].chars().count());
    assert_eq!(run.model_calls + run.skipped, run.keys);
    assert!(run.model_calls >= 1 && !run.first_word_ms.is_empty(), "{run:?}");
    assert!(run.first_word_ms.iter().all(|&t| t > 0.0 && t < KEY_TIMEOUT.as_millis() as f64), "{run:?}");
    drop(client);

    let p = typing_probe(cpu_config(&qwen06(), PromptFormat::Raw), &PROBE_TEXTS, READY_TIMEOUT, KEY_TIMEOUT).unwrap();
    let s = &p.stats;
    assert_eq!(s.keys, 100);
    assert!(s.model_calls > 0 && s.first_word_samples > 0, "{s:?}");
    let (p50, p95) = (s.first_word_p50_ms.unwrap(), s.first_word_p95_ms.unwrap());
    assert!(p50 > 0.0 && p50 <= p95 && p95 <= s.first_word_max_ms.unwrap(), "{s:?}");
    assert_eq!(s.prompt_tokens_per_s, p.ready.prompt_tokens_per_s);
    assert_eq!(p.runs.len(), 2);
    println!("qwen3-0.6b cpu x4: {s:?}");
}

#[test]
fn paced_typing_with_a_rewrite_running_and_rewrites_with_cancels() {
    let _g = lock();
    let client = Client::start(cpu_config(&qwen06(), PromptFormat::Raw)).unwrap();
    wait_ready(&client, READY_TIMEOUT).unwrap();
    let EngineState::Ready { pid, .. } = client.status().state else { panic!("not ready") };
    let mem = process::memory(pid).unwrap();
    assert!(mem.working_set > 200 << 20 && mem.private > 50 << 20, "the worker holds the model: {mem:?}");

    let load = RewriteLoad {
        instruction: "Rewrite the text more politely.".into(),
        text: "send me the report now, it is late again and nobody answers my mails. ".repeat(4),
        max_tokens: 24,
    };
    let alone = rewrite_run(&client, &load, None, Duration::from_secs(120)).unwrap();
    // 24 tokens end the variant before the model does: refused as cut off, or done if it was short
    assert!(alone.outcome == "done" || alone.outcome == "bound", "{alone:?}");
    let first = alone.first_token_ms.expect("a first piece");
    assert!(alone.pieces >= 1 && alone.pieces <= 24 && first > 0.0 && alone.total_ms >= first && alone.cancel_to_end_ms.is_none(), "{alone:?}");

    let long = RewriteLoad { max_tokens: 400, ..load.clone() };
    let c = rewrite_run(&client, &long, Some(CancelAt::Pieces(3)), Duration::from_secs(120)).unwrap();
    assert_eq!(c.outcome, "cancelled", "{c:?}");
    assert!(c.pieces >= 3 && c.pieces < 400 && c.cancel_to_end_ms.is_some_and(|t| t >= 0.0 && t < 5000.0), "{c:?}");
    let c = rewrite_run(&client, &long, Some(CancelAt::After(Duration::ZERO)), Duration::from_secs(120)).unwrap();
    assert_eq!((c.outcome.as_str(), c.pieces), ("cancelled", 0), "cancelled while the prompt is read: {c:?}");

    let text = PROBE_TEXTS[0];
    let prefix = "Notes from the call with the supplier.\n\n";
    let step = Duration::from_millis(150);
    let p = type_paced(&client, prefix, text, step, Some(&load), KEY_TIMEOUT).unwrap();
    let keys = text.chars().count() as u32;
    assert_eq!(p.keys, keys);
    assert_eq!(p.model_calls + p.skipped, keys);
    assert_eq!(p.calls.len() as u32, p.model_calls, "every model call has one ending: {:?}", p.calls);
    assert!(p.calls.iter().all(|c| c.outcome == "done" || c.outcome == "superseded"), "{:?}", p.calls);
    assert!(p.calls.iter().all(|c| c.first_word_ms.is_none_or(|f| f > 0.0 && f <= c.end_ms)), "{:?}", p.calls);
    assert!(!p.first_word_ms().is_empty() && p.first_word_within(KEY_TIMEOUT) as usize == p.first_word_ms().len());
    assert!(p.wall_ms >= 150.0 * f64::from(keys - 1), "keys are paced: {} ms", p.wall_ms);
    assert!(p.rewrites.iter().any(|r| (r.outcome == "done" || r.outcome == "bound") && r.pieces > 0), "a Rewrite ran during typing: {:?}", p.rewrites);

    let w = type_text_after(&client, prefix, PROBE_TEXTS[1], KEY_TIMEOUT).unwrap();
    assert_eq!(w.keys as usize, PROBE_TEXTS[1].chars().count());
    assert_eq!(w.full_ms.len() as u32, w.model_calls);
    assert_eq!(w.first_word_ms.len() as u32 + w.no_word, w.model_calls);

    let st = client.status();
    assert_eq!(st.restarts, 0);
    assert!(st.longest_silence > Duration::ZERO && st.longest_silence < st.hang_threshold, "{st:?}");
}

#[test]
fn choice_takes_the_cache_and_a_new_driver_probes_again() {
    let _g = lock();
    let qwen17 = model("qwen3-1.7b").unwrap();
    let path = models_dir().join(qwen17.hf_file);
    assert!(path.exists(), "{} missing", path.display());
    let models = vec![(qwen17, path)];
    let mut hw = hardware::detect().unwrap();
    // The card's own probe is what this test checks, whatever other programs hold on it right now (another
    // model may run on it): without the adapter id the choice and the launch skip the system-wide memory check.
    for g in &mut hw.gpus {
        g.luid = None;
        g.dedicated_used_bytes = None;
    }
    let mut bundles: Vec<BundleProbe> = vec![probe_bundle(&exe(), Accelerator::Cpu, &cpu_lib(), None, BUNDLE_PROBE_TIMEOUT)];
    let has_nvidia = hw.gpus.iter().any(|g| g.vendor == GpuVendor::Nvidia);
    if has_nvidia {
        bundles.insert(0, probe_bundle(&exe(), Accelerator::Cuda, &libs().join("cuda-13.4"), Some(&libs().join("cudart-13.4")), BUNDLE_PROBE_TIMEOUT));
    }
    let state = temp("choice-state");
    let mut opts = setup::SetupOptions::new(exe(), libs(), models_dir(), state.clone(), 1.0);

    // 1 ms: nothing keeps up; the lightest model on disk, marked as not keeping up.
    let mut launches = Vec::new();
    let d = setup::choose(&opts, &hw, &bundles, &models, &mut |l| launches.push(l.log_line())).unwrap();
    println!("target 1 ms: {}", serde_json::to_string(&d).unwrap());
    assert_eq!((d.model.as_deref(), d.keeps_up), (Some("qwen3-1.7b"), false));
    assert_eq!(d.threads, cpu_threads(&hw));
    let fresh = d.probes.iter().filter(|p| !p.cached).count();
    assert!(fresh >= 1, "{:?}", d.probes);
    // every measured probe started one worker and said so
    assert_eq!(launches.len(), fresh, "{launches:?}");
    assert!(launches.iter().all(|l| l["mode"] == "speed_probe" && l["model"] == "qwen3-1.7b"), "{launches:?}");
    assert!(state.join(setup::SPEED_CACHE_FILE).exists());

    // 10 s: keeps up; the same key, so nothing is measured again.
    opts.target_p95_ms = 10_000.0;
    let t = Instant::now();
    let mut launches = 0;
    let d2 = setup::choose(&opts, &hw, &bundles, &models, &mut |_| launches += 1).unwrap();
    assert_eq!(launches, 0, "a cached result starts no worker");
    assert_eq!((d2.model.as_deref(), d2.keeps_up), (Some("qwen3-1.7b"), true));
    assert!(!d2.probes.is_empty() && d2.probes.iter().all(|p| p.cached), "{:?}", d2.probes);
    assert!(t.elapsed() < Duration::from_secs(2), "the cached choice took {:?}", t.elapsed());
    assert_eq!(d2.accelerator, d.accelerator);

    // A new card driver: the card is probed again, the processor result is kept.
    assert!(has_nvidia, "this check needs a card the probe runs on");
    for g in &mut hw.gpus {
        g.driver_version.push_str(".1");
    }
    let d3 = setup::choose(&opts, &hw, &bundles, &models, &mut |_| ()).unwrap();
    let again: Vec<_> = d3.probes.iter().filter(|p| !p.cached).map(|p| p.accelerator).collect();
    assert!(!again.is_empty() && again.iter().all(|a| a.is_gpu()), "{:?}", d3.probes);
    assert!(d3.probes.iter().any(|p| p.cached && p.accelerator == Accelerator::Cpu), "{:?}", d3.probes);
}

#[test]
fn video_memory_in_use_by_all_programs_is_read_per_card() {
    let hw = hardware::detect().unwrap();
    let usage = hardware::dedicated_usage().unwrap();
    let cards: Vec<_> = hw.gpus.iter().filter(|g| g.vendor == GpuVendor::Nvidia).collect();
    assert!(!cards.is_empty(), "this check needs an NVIDIA card");
    for g in cards {
        let luid = g.luid.expect("DXGI gives every adapter a LUID");
        let used = hardware::adapter_dedicated_used(luid).unwrap();
        println!("{}: {} MiB of {} MiB in use by all programs", g.name, used >> 20, g.dedicated_memory_bytes >> 20);
        // Any load of other programs: the desktop alone holds some of it, and it never exceeds the card.
        assert!(used > 0 && used <= g.dedicated_memory_bytes, "{used} of {}", g.dedicated_memory_bytes);
        assert!(g.dedicated_used_bytes.is_some_and(|d| d > 0 && d <= g.dedicated_memory_bytes), "{g:?}");
        assert!(usage.iter().any(|(l, _)| *l == luid));
    }
    assert!(hardware::adapter_dedicated_used(0xFFFF_FFFF_FFFF).is_err());
}

#[test]
fn closing_the_client_waits_until_the_worker_is_gone() {
    let _g = lock();
    let client = Client::start(cpu_config(&qwen06(), PromptFormat::Raw)).unwrap();
    wait_ready(&client, READY_TIMEOUT).unwrap();
    let EngineState::Ready { pid, .. } = client.status().state else { panic!("not ready") };
    assert!(process::memory(pid).is_ok());
    drop(client);
    // The process has ended when the client is: the next worker may count on its memory.
    assert!(has_ended(pid), "worker {pid} still runs after the client closed");
    // A process that has ended can still be opened while someone holds a handle to it (here, for a moment, the
    // client's thread that waits for the worker's exit); its memory is released all the same.
    if let Ok(m) = process::memory(pid) {
        assert!(m.private < 1 << 20 && m.working_set < 1 << 20, "worker {pid} has ended but still holds its memory: {m:?}");
    }
}

/// Whether process `pid` has ended: either no process object with that id is left, or the one still held open by a
/// handle somewhere is signalled (its threads are gone and its address space is released).
fn has_ended(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    // SAFETY: the handle is opened only to wait on it, the wait does not block (0 ms) and the handle is closed.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else { return true };
        let ended = WaitForSingleObject(h, 0) == WAIT_OBJECT_0;
        let _ = CloseHandle(h);
        ended
    }
}
