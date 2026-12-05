//! Engine measurements through the product's own code: the engine
//! client and worker process, `probe::type_text_after` / `type_paced` / `rewrite_run`, `hardware::detect`, the bundle
//! probe for device memory, and `core::fetch` for the live download. Not part of the delivery.
//!
//! bench run --exe FILE --accel cuda|vulkan|cpu --lib DIR [--cudart DIR] --device NAME --model FILE [--format turn|raw]
//!           [--threads N] --cpu-lib DIR --text FILE [--text FILE ...] [--max-chars N] --context FILE
//!           --passes wait,wait-ctx,paced-ctx,paced-ctx-slow,paced-ctx-rw,rewrite [--step-ms N] [--slow-step-ms N]
//!           [--rw-tokens N] [--rw-prompt-tokens N] [--rw-runs N] [--hang-ms N] --out FILE
//!     One worker on one device; the passes in order. `wait`: letter by letter, each suggestion awaited; `paced`: a key
//!     every step from the key schedule, stale suggestions superseded; `-ctx`: the unchanged beginning of
//!     `--context` before the typed text; `-rw`: a Rewrite of about `--rw-prompt-tokens` prompt tokens kept running;
//!     `rewrite`: Rewrites alone and cancels. The Rewrite text is cut to size with the model's own tokenizer, loaded
//!     on the processor bundle `--cpu-lib` in this process before the worker starts.
//! bench download --libs DIR --models DIR --model ID --out FILE
//!     Downloads a catalog model with `core::fetch` from its real address, cancels once past the middle, then
//!     resumes; records where the resume started, the size and the checksum.

use std::collections::HashMap;
use std::ffi::{c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use writepilot_core::catalog::{self, PromptFormat};
use writepilot_core::download::{HttpTransport, part_path, state_path};
use writepilot_core::fetch::{self, FetchError, FetchEvent, Item, Layout, Retry};
use writepilot_core::select::Accelerator;
use writepilot_core::setup::percentile;
use writepilot_core::supervisor::{EngineState, Status};
use writepilot_engine::client::{Client, ClientConfig, Launch};
use writepilot_engine::probe::{self, CancelAt, PacedRun, RewriteLoad, RewriteRun, TypingRun};
use writepilot_engine::{ffi, hardware, model, process};

struct Args {
    mode: String,
    opts: HashMap<String, Vec<String>>,
}

impl Args {
    fn parse() -> Result<Args, String> {
        let mut it = std::env::args().skip(1);
        let mode = it.next().ok_or("mode missing: run | download")?;
        let mut opts: HashMap<String, Vec<String>> = HashMap::new();
        while let Some(k) = it.next() {
            let key = k.strip_prefix("--").ok_or(format!("unexpected argument {k}"))?.to_string();
            let v = it.next().ok_or(format!("value missing for --{key}"))?;
            opts.entry(key).or_default().push(v);
        }
        Ok(Args { mode, opts })
    }
    fn get(&self, k: &str) -> Option<&str> {
        self.opts.get(k).and_then(|v| v.last()).map(String::as_str)
    }
    fn req(&self, k: &str) -> Result<&str, String> {
        self.get(k).ok_or(format!("--{k} is required"))
    }
    fn all(&self, k: &str) -> Vec<&str> {
        self.opts.get(k).map(|v| v.iter().map(String::as_str).collect()).unwrap_or_default()
    }
    fn num<T: std::str::FromStr>(&self, k: &str, default: T) -> Result<T, String> {
        self.get(k).map_or(Ok(default), |v| v.parse().map_err(|_| format!("bad --{k} {v}")))
    }
}

/// What the heartbeat prints: a remote session may drop a connection after 60 s without output.
static NOW: Mutex<String> = Mutex::new(String::new());

fn doing(what: &str) {
    println!("bench: {what}");
    if let Ok(mut n) = NOW.lock() {
        *n = what.to_string();
    }
}

fn heartbeat() {
    let t = Instant::now();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_secs(20));
            let n = NOW.lock().map(|n| n.clone()).unwrap_or_default();
            println!("... {:.0} s, {n}", t.elapsed().as_secs_f64());
        }
    });
}

fn stats(mut v: Vec<f64>) -> Value {
    v.sort_by(f64::total_cmp);
    json!({"n": v.len(), "p50": percentile(&v, 0.5), "p95": percentile(&v, 0.95), "p99": percentile(&v, 0.99), "max": v.last()})
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn status_json(s: &Status) -> Value {
    json!({"restarts": s.restarts, "generation": s.generation, "longest_silence_ms": ms(s.longest_silence),
        "hang_threshold_ms": ms(s.hang_threshold), "failures_in_window": s.failures_in_window})
}

fn read_text(p: &str) -> Result<String, String> {
    std::fs::read_to_string(p).map(|s| s.replace("\r\n", "\n").trim_end().to_string()).map_err(|e| format!("{p}: {e}"))
}

unsafe extern "C" fn quiet(_level: i32, _text: *const c_char, _user: *mut c_void) {}

/// The Rewrite text: `base` repeated and cut at a word so that the whole Rewrite prompt of this model is at most
/// `target` tokens. Returns the text and its prompt length.
fn size_rewrite(cpu_lib: &Path, model_path: &Path, instruction: &str, base: &str, target: usize) -> Result<(String, usize), String> {
    let api = ffi::bundle(cpu_lib, None, Some(quiet))?;
    let opts = model::ModelOptions { device: None, n_ctx: 4096, n_batch: 512, n_threads: 4 };
    let m = model::load(api, model_path, &opts)?;
    let long = format!("{base}\n\n").repeat(6);
    let words: Vec<&str> = long.split_inclusive(' ').collect();
    let count = |n: usize| model::rewrite_prompt(&m.rewrite, instruction, words[..n].concat().trim_end()).map(|p| p.len());
    if count(words.len())? <= target {
        return Err(format!("the Rewrite base text is shorter than {target} tokens"));
    }
    let (mut lo, mut hi) = (1usize, words.len());
    while lo + 1 < hi {
        let mid = (lo + hi) / 2;
        if count(mid)? <= target { lo = mid } else { hi = mid }
    }
    Ok((words[..lo].concat().trim_end().to_string(), count(lo)?))
}

/// Free and total memory of `device` as a separate bundle probe sees it.
fn device_memory(exe: &Path, launch: &Launch) -> Value {
    if launch.accelerator == Accelerator::Cpu {
        return Value::Null;
    }
    let p = probe::probe_bundle(exe, launch.accelerator, &launch.lib, launch.cudart.as_deref(), probe::BUNDLE_PROBE_TIMEOUT);
    match p.devices.iter().find(|d| d.name == launch.device) {
        Some(d) => json!({"free_bytes": d.free_bytes, "total_bytes": d.total_bytes, "description": d.description, "kind": d.kind}),
        None => json!({"error": p.failure}),
    }
}

/// Video memory from the Windows counters "GPU Adapter Memory" (whole adapters) and "GPU Process Memory" (the worker,
/// when `pid` is given), bytes per adapter LUID. A bundle probe in another process cannot see the worker's video
/// memory on Windows (its free memory stays the same), so the counters are recorded as well.
fn gpu_counters(pid: Option<u32>) -> Value {
    let mut cmd = std::process::Command::new("typeperf");
    cmd.args(["-sc", "1", r"\GPU Adapter Memory(*)\Dedicated Usage", r"\GPU Adapter Memory(*)\Shared Usage"]);
    if pid.is_some() {
        cmd.args([r"\GPU Process Memory(*)\Dedicated Usage", r"\GPU Process Memory(*)\Shared Usage"]);
    }
    let out = match probe::run_with_timeout(cmd, Duration::from_secs(30)) {
        Ok((_, out)) => out,
        Err(e) => return json!({"error": e}),
    };
    let rows: Vec<Vec<String>> = out
        .lines()
        .filter(|l| l.starts_with('"'))
        .map(|l| l.split("\",\"").map(|c| c.trim_matches('"').to_string()).collect())
        .collect();
    let (Some(head), Some(vals)) = (rows.first(), rows.get(1)) else { return json!({"error": "no counter rows"}) };
    let mut adapters = serde_json::Map::new();
    let mut worker = serde_json::Map::new();
    let tag = pid.map(|p| format!("(pid_{p}_"));
    for (h, v) in head.iter().zip(vals).skip(1) {
        let Ok(bytes) = v.parse::<f64>() else { continue };
        let kind = if h.ends_with("Dedicated Usage") { "dedicated" } else { "shared" };
        let inst = h.split('(').nth(1).and_then(|x| x.split(')').next()).unwrap_or_default();
        let luid = inst.find("luid_").map(|i| inst[i..].to_string()).unwrap_or_default();
        if h.contains("GPU Adapter Memory") {
            adapters.entry(luid).or_insert_with(|| json!({}))[kind] = json!(bytes as u64);
        } else if tag.as_deref().is_some_and(|t| h.contains(t)) && bytes > 0.0 {
            worker.entry(luid).or_insert_with(|| json!({}))[kind] = json!(bytes as u64);
        }
    }
    json!({"adapters": adapters, "worker": worker})
}

fn memory_json(pid: u32) -> Value {
    match process::memory(pid) {
        Ok(m) => serde_json::to_value(m).unwrap_or(Value::Null),
        Err(e) => json!({"error": e}),
    }
}

fn typing_summary(runs: &[(String, TypingRun)]) -> Value {
    let sum = |f: fn(&TypingRun) -> u32| runs.iter().map(|(_, r)| f(r)).sum::<u32>();
    let keys = sum(|r| r.keys);
    let first: Vec<f64> = runs.iter().flat_map(|(_, r)| r.first_word_ms.iter().copied()).collect();
    let full: Vec<f64> = runs.iter().flat_map(|(_, r)| r.full_ms.iter().copied()).collect();
    json!({
        "keys": keys, "model_calls": sum(|r| r.model_calls), "skipped": sum(|r| r.skipped),
        "skip_share": if keys > 0 { f64::from(sum(|r| r.skipped)) / f64::from(keys) } else { 0.0 },
        "no_word": sum(|r| r.no_word), "first_word_ms": stats(first), "full_ms": stats(full),
        "texts": runs.iter().map(|(n, r)| json!({"text": n, "keys": r.keys, "model_calls": r.model_calls, "skipped": r.skipped,
            "no_word": r.no_word, "first_word_ms": stats(r.first_word_ms.clone()), "full_ms": stats(r.full_ms.clone())})).collect::<Vec<_>>(),
    })
}

fn rewrites_summary(r: &[RewriteRun]) -> Value {
    let done: Vec<&RewriteRun> = r.iter().filter(|r| r.outcome == "done").collect();
    json!({
        "ended": r.len(), "done": done.len(),
        "first_token_ms": stats(done.iter().filter_map(|r| r.first_token_ms).collect()),
        "pieces_per_s": stats(done.iter().filter_map(|r| r.pieces_per_s()).collect()),
        "pieces": stats(done.iter().map(|r| f64::from(r.pieces)).collect()),
        "total_ms": stats(done.iter().map(|r| r.total_ms).collect()),
        "runs": r,
    })
}

fn paced_summary(runs: &[(String, PacedRun)], step: Duration) -> Value {
    let keys: u32 = runs.iter().map(|(_, r)| r.keys).sum();
    let calls: u32 = runs.iter().map(|(_, r)| r.model_calls).sum();
    let skipped: u32 = runs.iter().map(|(_, r)| r.skipped).sum();
    let first: Vec<f64> = runs.iter().flat_map(|(_, r)| r.first_word_ms()).collect();
    let end_done: Vec<f64> = runs.iter().flat_map(|(_, r)| r.calls.iter().filter(|c| c.outcome == "done").map(|c| c.end_ms)).collect();
    let superseded: u32 = runs.iter().map(|(_, r)| r.superseded_without_word()).sum();
    let no_word: u32 = runs.iter().map(|(_, r)| r.done_without_word()).sum();
    let in_time: u32 = runs.iter().map(|(_, r)| r.first_word_within(step)).sum();
    let rewrites: Vec<RewriteRun> = runs.iter().flat_map(|(_, r)| r.rewrites.iter().cloned()).collect();
    json!({
        "step_ms": ms(step), "late_ms_max": runs.iter().map(|(_, r)| r.late_ms_max).fold(0.0, f64::max), "keys": keys, "model_calls": calls, "skipped": skipped,
        "skip_share": if keys > 0 { f64::from(skipped) / f64::from(keys) } else { 0.0 },
        "first_word_ms": stats(first.clone()), "full_ms": stats(end_done),
        "superseded_without_word": superseded, "done_without_word": no_word,
        "first_word_within_step": in_time,
        "first_word_within_step_share": if calls > 0 { f64::from(in_time) / f64::from(calls) } else { 0.0 },
        "rewrites": if rewrites.is_empty() { Value::Null } else { rewrites_summary(&rewrites) },
        "texts": runs.iter().map(|(n, r)| json!({"text": n, "keys": r.keys, "model_calls": r.model_calls, "skipped": r.skipped,
            "superseded_without_word": r.superseded_without_word(), "first_word_ms": stats(r.first_word_ms()), "wall_ms": r.wall_ms,
            "calls": r.calls})).collect::<Vec<_>>(),
    })
}

fn mode_run(a: &Args) -> Result<Value, String> {
    let exe = PathBuf::from(a.req("exe")?);
    let accelerator = match a.req("accel")? {
        "cuda" => Accelerator::Cuda,
        "vulkan" => Accelerator::Vulkan,
        "cpu" => Accelerator::Cpu,
        x => return Err(format!("--accel {x}")),
    };
    let launch = Launch { accelerator, lib: PathBuf::from(a.req("lib")?), cudart: a.get("cudart").map(PathBuf::from), device: a.req("device")?.to_string(), vram: None };
    let model_path = PathBuf::from(a.req("model")?);
    let format = if a.get("format") == Some("raw") { PromptFormat::Raw } else { PromptFormat::Turn };
    let threads: i32 = a.num("threads", 8)?;
    let max_chars: usize = a.num("max-chars", usize::MAX)?;
    let mut texts = Vec::new();
    for p in a.all("text") {
        let t = read_text(p)?;
        let name = Path::new(p).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        texts.push((name, t.chars().take(max_chars).collect::<String>()));
    }
    let context = format!("{}\n\n", read_text(a.req("context")?)?);
    let passes: Vec<String> = a.req("passes")?.split(',').map(str::to_string).collect();
    let step = Duration::from_millis(a.num("step-ms", 100)?);
    let slow_step = Duration::from_millis(a.num("slow-step-ms", 250)?);
    let rw_tokens: u32 = a.num("rw-tokens", 300)?;
    let rw_prompt: usize = a.num("rw-prompt-tokens", 1500)?;
    let rw_runs: u32 = a.num("rw-runs", 2)?;

    doing("hardware");
    let hw = hardware::detect()?;
    let needs_rw = passes.iter().any(|p| p.ends_with("-rw") || p == "rewrite");
    let instruction = "Rewrite the following text so that it reads clearly and concisely. Keep its meaning and facts.";
    let rewrite = if needs_rw {
        doing("sizing the Rewrite text with the model's tokenizer");
        let (text, tokens) = size_rewrite(Path::new(a.req("cpu-lib")?), &model_path, instruction, context.trim_end(), rw_prompt)?;
        Some((RewriteLoad { instruction: instruction.to_string(), text, max_tokens: rw_tokens }, tokens))
    } else {
        None
    };

    doing("device memory before the engine");
    let vram_before = device_memory(&exe, &launch);
    let gpu_before = gpu_counters(None);
    let mut cfg = ClientConfig::new(exe.clone(), model_path.clone(), format, vec![launch.clone()]);
    cfg.threads = threads;
    if let Some(h) = a.get("hang-ms") {
        // only for runs that must see past a false restart; the result records the threshold used
        let h = Duration::from_millis(h.parse().map_err(|_| "bad --hang-ms")?);
        cfg.supervisor.hang_gpu = h;
        cfg.supervisor.hang_cpu = h;
    }
    let defaults = json!({"portion_budget_ms": ms(cfg.portion_budget), "hang_gpu_ms": ms(cfg.supervisor.hang_gpu),
        "hang_cpu_ms": ms(cfg.supervisor.hang_cpu), "start_timeout_ms": ms(cfg.supervisor.start_timeout),
        "hang_chunk_factor": cfg.supervisor.hang_chunk_factor, "ctx": cfg.ctx, "batch": cfg.batch, "threads": cfg.threads});
    doing("starting the engine");
    let started = Instant::now();
    let client = Client::start(cfg)?;
    let ready = probe::wait_ready(&client, probe::READY_TIMEOUT)?;
    let start_ms = ms(started.elapsed());
    let pid = match client.status().state {
        EngineState::Ready { pid, .. } => pid,
        s => return Err(format!("not ready after the ready event: {s:?}")),
    };
    println!("bench: ready on {} in {:.0} ms: prompt {:.0} tok/s, portion {}, warm-up {:.0} ms", ready.device, start_ms, ready.prompt_tokens_per_s, ready.portion_tokens, ready.warmup_ms);
    let mem_ready = memory_json(pid);
    doing("device memory after warm-up");
    let vram_ready = device_memory(&exe, &launch);
    let gpu_ready = gpu_counters(Some(pid));

    let mut out_passes = Vec::new();
    for pass in &passes {
        doing(&format!("pass {pass}"));
        let t = Instant::now();
        let ctx = pass.contains("-ctx");
        let prefix = if ctx { context.as_str() } else { "" };
        let r: Result<Value, String> = (|| Ok(match pass.as_str() {
            "wait" | "wait-ctx" => {
                let mut runs = Vec::new();
                for (n, text) in &texts {
                    runs.push((n.clone(), probe::type_text_after(&client, prefix, text, probe::KEY_TIMEOUT)?));
                }
                typing_summary(&runs)
            }
            "paced" | "paced-ctx" | "paced-ctx-slow" | "paced-ctx-rw" => {
                let s = if pass.ends_with("-slow") { slow_step } else { step };
                let rw = if pass.ends_with("-rw") { rewrite.as_ref().map(|(l, _)| l) } else { None };
                let mut runs = Vec::new();
                for (n, text) in &texts {
                    runs.push((n.clone(), probe::type_paced(&client, prefix, text, s, rw, probe::KEY_TIMEOUT)?));
                }
                paced_summary(&runs, s)
            }
            "rewrite" => {
                let (load, _) = rewrite.as_ref().ok_or("no Rewrite text")?;
                let timeout = Duration::from_secs(300);
                let mut alone = Vec::new();
                for _ in 0..rw_runs {
                    alone.push(probe::rewrite_run(&client, load, None, timeout)?);
                }
                let first = alone.iter().filter_map(|r| r.first_token_ms).fold(f64::NAN, f64::min);
                let mut cancels = Vec::new();
                for i in 0..6 {
                    let at = if i < 3 {
                        CancelAt::After(Duration::from_secs_f64(first.max(10.0) * (0.3 + 0.2 * f64::from(i)) / 1000.0))
                    } else {
                        CancelAt::Pieces(10 + 10 * (i - 3))
                    };
                    let r = probe::rewrite_run(&client, load, Some(at), timeout)?;
                    cancels.push(json!({"at": format!("{at:?}"), "phase": if r.first_token_ms.is_some() { "output" } else { "prompt" }, "run": r}));
                }
                let cancel_ms: Vec<f64> = cancels.iter().filter_map(|c| c["run"]["cancel_to_end_ms"].as_f64()).collect();
                json!({"alone": rewrites_summary(&alone), "cancels": cancels, "cancel_to_end_ms": stats(cancel_ms)})
            }
            p => return Err(format!("unknown pass {p}")),
        }))();
        let mut v = match r {
            Ok(v) => v,
            Err(e) => {
                // a failed pass (a restart of the worker) is a result: record it and go on once the engine is back
                println!("bench: pass {pass} failed: {e}");
                let back = wait_back(&client, probe::READY_TIMEOUT);
                json!({"error": e, "engine_back": back})
            }
        };
        v["pass"] = json!(pass);
        v["context"] = json!(ctx);
        v["wall_s"] = json!(t.elapsed().as_secs_f64());
        v["status_after"] = status_json(&client.status());
        v["memory_after"] = memory_json(pid);
        println!(
            "bench: {pass}: calls {} first word p50 {} p95 {} p99 {} silence {:.0} ms restarts {}",
            v["model_calls"], v["first_word_ms"]["p50"], v["first_word_ms"]["p95"], v["first_word_ms"]["p99"], ms(client.status().longest_silence), client.status().restarts
        );
        out_passes.push(v);
    }
    let status_end = status_json(&client.status());
    let mem_end = memory_json(pid);
    drop(client);
    Ok(json!({
        "mode": "run", "date": unix_now(), "hardware": hw, "accelerator": format!("{accelerator:?}"), "device": launch.device,
        "lib": launch.lib, "model": model_path.file_name().map(|s| s.to_string_lossy().into_owned()), "format": format!("{format:?}"),
        "threads": threads, "max_chars": if max_chars == usize::MAX { Value::Null } else { json!(max_chars) },
        "texts": texts.iter().map(|(n, t)| json!({"name": n, "chars": t.chars().count()})).collect::<Vec<_>>(),
        "context_chars": context.chars().count(),
        "rewrite": rewrite.as_ref().map(|(l, n)| json!({"prompt_tokens": n, "max_tokens": l.max_tokens, "text_chars": l.text.chars().count()})),
        "defaults": defaults, "start_ms": start_ms, "ready": ready,
        "vram_before": vram_before, "vram_ready": vram_ready, "gpu_counters_before": gpu_before, "gpu_counters_ready": gpu_ready, "memory_ready": mem_ready, "memory_end": mem_end,
        "status_end": status_end, "passes": out_passes,
    }))
}

/// After a failed pass: waits until the engine is ready again (the supervisor restarts the worker on its own).
fn wait_back(client: &Client, timeout: Duration) -> bool {
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        while client.events().try_recv().is_ok() {}
        if matches!(client.status().state, EngineState::Ready { .. }) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn mode_download(a: &Args) -> Result<Value, String> {
    let m = catalog::model(a.req("model")?).ok_or("no such catalog model")?;
    let layout = Layout { libs: PathBuf::from(a.req("libs")?), models: PathBuf::from(a.req("models")?) };
    let item = Item::model(&layout, m);
    let path = layout.model_path(m);
    if item.is_ready() || path.exists() {
        return Err(format!("{} is already on disk: a live download needs it absent", path.display()));
    }
    let transport = HttpTransport::new();
    let retry = Retry::default();
    let half = m.size_bytes / 2;

    doing(&format!("download {} ({} bytes) until past the middle", m.id, m.size_bytes));
    let cancel = Arc::new(AtomicBool::new(false));
    let mut events1 = Vec::new();
    let mut received_at_cancel = 0u64;
    let mut last_print = 0u64;
    let t1 = Instant::now();
    let r1 = fetch::fetch(std::slice::from_ref(&item), &transport, &cancel, &retry, &mut |e| {
        match &e {
            FetchEvent::Progress { received, total, .. } => {
                if *received >= last_print + total / 10 {
                    last_print = *received;
                    println!("bench: {received} / {total}");
                }
                if *received >= half && !cancel.load(Ordering::Relaxed) {
                    received_at_cancel = *received;
                    cancel.store(true, Ordering::Relaxed);
                }
            }
            other => events1.push(serde_json::to_value(other).unwrap_or(Value::Null)),
        }
    });
    let first_ms = ms(t1.elapsed());
    let first_result = match &r1 {
        Ok(()) => "finished (the cancel came too late)".to_string(),
        Err(FetchError::Cancelled) => "cancelled".to_string(),
        Err(e) => format!("error: {e}"),
    };
    let part = part_path(&path);
    let part_bytes = std::fs::metadata(&part).map(|m| m.len()).ok();
    let state = std::fs::read_to_string(state_path(&path)).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let state_received = state.as_ref().and_then(|s| s["received"].as_u64());
    println!("bench: first attempt {first_result} at {received_at_cancel} bytes; part file {part_bytes:?}, state {state_received:?}");

    doing("resuming the download");
    cancel.store(false, Ordering::Relaxed);
    let mut first_progress: Option<u64> = None;
    let mut events2 = Vec::new();
    last_print = 0;
    let t2 = Instant::now();
    let r2 = fetch::fetch(std::slice::from_ref(&item), &transport, &cancel, &retry, &mut |e| match &e {
        FetchEvent::Progress { received, total, .. } => {
            first_progress.get_or_insert(*received);
            if *received >= last_print + total / 10 {
                last_print = *received;
                println!("bench: {received} / {total}");
            }
        }
        other => events2.push(serde_json::to_value(other).unwrap_or(Value::Null)),
    });
    let second_ms = ms(t2.elapsed());
    let second_result = match &r2 {
        Ok(()) => "finished".to_string(),
        Err(e) => format!("error: {e}"),
    };
    let size_on_disk = std::fs::metadata(&path).map(|m| m.len()).ok();
    Ok(json!({
        "mode": "download", "date": unix_now(), "model": m.id, "url": m.url(), "size_bytes": m.size_bytes, "sha256_catalog": m.sha256,
        "first": {"result": first_result, "ms": first_ms, "received_at_cancel": received_at_cancel, "part_bytes": part_bytes,
            "state_received": state_received, "events": events1},
        "resume": {"result": second_result, "ms": second_ms, "first_progress_received": first_progress, "events": events2},
        "size_on_disk": size_on_disk, "ready_by_stamp": item.is_ready(), "part_left": part.exists(),
    }))
}

fn main() {
    heartbeat();
    let a = match Args::parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("bench: {e}");
            std::process::exit(2);
        }
    };
    let r = match a.mode.as_str() {
        "run" => mode_run(&a),
        "download" => mode_download(&a),
        m => Err(format!("unknown mode {m}")),
    };
    let out = a.get("out").map(PathBuf::from);
    let v = match r {
        Ok(v) => v,
        Err(e) => json!({"error": e}),
    };
    let failed = v.get("error").is_some();
    if failed {
        println!("bench: FAILED: {}", v["error"]);
    }
    if let Some(out) = out {
        if let Err(e) = std::fs::write(&out, serde_json::to_string_pretty(&v).unwrap_or_default()) {
            println!("bench: cannot write {}: {e}", out.display());
            std::process::exit(1);
        }
        println!("bench: wrote {}", out.display());
    }
    std::process::exit(if failed { 1 } else { 0 });
}
