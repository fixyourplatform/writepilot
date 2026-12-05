//! writepilot-engine: the engine worker process and the device listing.
//!
//! writepilot-engine worker  --pipe-in H --pipe-out H --lib DIR [--cudart DIR] --model FILE --device cpu|NAME
//!                           [--format turn|raw] [--threads N] [--ctx N] [--batch N] [--portion-ms N]
//!     The engine for one client. Started by the engine client, which passes the inherited pipe handles; standard
//!     input and output are not used for the protocol.
//! writepilot-engine devices --lib DIR [--cudart DIR]
//!     Loads one llama.cpp bundle, prints JSON with the registered devices and their memory, and why backend DLLs of
//!     the directory that did not register fail to load; exits. One run per bundle: a process loads only one.
//! writepilot-engine hardware
//!     Prints the detected machine (processor, memory, video cards with driver versions, power) as JSON.
//! writepilot-engine setup --libs DIR --models DIR --state DIR --target-ms N
//!     The choice on this machine: hardware, a probe of every bundle in DIR, catalog models on disk, speed probes
//!     (cached in the state directory), and the chosen accelerator, device, model and threads, as JSON.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use writepilot_core::catalog::PromptFormat;
use writepilot_engine::{ffi, hardware, model, process, setup, worker};

struct Args {
    mode: String,
    opts: HashMap<String, String>,
}

impl Args {
    fn parse() -> Result<Args, String> {
        let mut it = std::env::args().skip(1);
        let mode = it.next().ok_or("mode missing: worker | devices | hardware | setup")?;
        let mut opts = HashMap::new();
        while let Some(k) = it.next() {
            let key = k.strip_prefix("--").ok_or(format!("unexpected argument {k}"))?.to_string();
            let v = it.next().ok_or(format!("value missing for --{key}"))?;
            opts.insert(key, v);
        }
        Ok(Args { mode, opts })
    }

    fn get(&self, k: &str) -> Option<&str> {
        self.opts.get(k).map(String::as_str)
    }

    fn req(&self, k: &str) -> Result<&str, String> {
        self.get(k).ok_or(format!("--{k} is required"))
    }

    fn num<T: std::str::FromStr>(&self, k: &str, default: T) -> Result<T, String> {
        self.get(k).map_or(Ok(default), |v| v.parse().map_err(|_| format!("--{k}: not a number: {v}")))
    }
}

fn mode_worker(a: &Args) -> Result<(), String> {
    let input = process::inherited_pipe(a.req("pipe-in")?)?;
    let output = process::inherited_pipe(a.req("pipe-out")?)?;
    let format = match a.get("format").unwrap_or("turn") {
        "turn" => PromptFormat::Turn,
        "raw" => PromptFormat::Raw,
        f => return Err(format!("--format {f}: turn or raw")),
    };
    let opts = worker::WorkerOptions {
        lib: PathBuf::from(a.req("lib")?),
        cudart: a.get("cudart").map(PathBuf::from),
        model: PathBuf::from(a.req("model")?),
        device: a.get("device").unwrap_or("cpu").to_string(),
        format,
        threads: a.num("threads", 8)?,
        ctx: a.num("ctx", 4096)?,
        batch: a.num("batch", 512)?,
        portion_budget: Duration::from_millis(a.num("portion-ms", 110)?),
    };
    worker::run(&opts, input, output)
}

fn mode_devices(a: &Args) -> Result<Value, String> {
    let lib = PathBuf::from(a.req("lib")?);
    let cudart = a.get("cudart").map(PathBuf::from);
    let api = ffi::bundle(&lib, cudart.as_deref(), None)?;
    // SAFETY: indices are below ggml_backend_reg_count; names are static strings of the library.
    let registries: Vec<String> = unsafe { (0..(api.ggml_backend_reg_count)()).map(|i| ffi::cstr((api.ggml_backend_reg_name)((api.ggml_backend_reg_get)(i)))).collect() };
    let devices: Vec<Value> = model::devices(api)
        .iter()
        .map(|d| json!({"name": d.name, "description": d.description, "type": d.kind, "free_bytes": d.free_bytes, "total_bytes": d.total_bytes}))
        .collect();
    // ggml skips a backend DLL that does not load without saying why; loading it here gives the Windows error
    let mut backend_dlls = serde_json::Map::new();
    for f in std::fs::read_dir(&lib).map_err(|e| format!("{}: {e}", lib.display()))?.flatten() {
        let name = f.file_name().to_string_lossy().into_owned();
        if name.starts_with("ggml-") && name.ends_with(".dll") && !name.starts_with("ggml-cpu-") && name != "ggml-base.dll" && name != "ggml.dll" {
            backend_dlls.insert(name, json!(ffi::try_load(&f.path()).err().unwrap_or_else(|| "loads".into())));
        }
    }
    Ok(json!({"lib": lib, "cudart": cudart, "registries": registries, "devices": devices, "backend_dlls": backend_dlls}))
}

fn mode_setup(a: &Args) -> Result<Value, String> {
    let exe = std::env::current_exe().map_err(|e| format!("own path: {e}"))?;
    let target: f64 = a.req("target-ms")?.parse().map_err(|_| "--target-ms: not a number".to_string())?;
    let mut opts = setup::SetupOptions::new(exe, PathBuf::from(a.req("libs")?), PathBuf::from(a.req("models")?), PathBuf::from(a.req("state")?), target);
    // --choice: a catalog id or the path of the user's own .gguf file (instruct models: turn format).
    if let Some(c) = a.get("choice") {
        opts.user_choice = Some(match writepilot_core::catalog::model(c) {
            Some(m) => setup::UserChoice::Catalog(m),
            None => {
                let path = PathBuf::from(c);
                writepilot_core::catalog::ModelSource::user_file(&path).map_err(|e| format!("--choice {c}: {e}"))?;
                let size_bytes = std::fs::metadata(&path).map_err(|e| format!("--choice {c}: {e}"))?.len();
                setup::UserChoice::File { path, size_bytes, prompt_format: PromptFormat::Turn }
            }
        });
    }
    let report = setup::run(&opts)?;
    serde_json::to_value(&report).map_err(|e| e.to_string())
}

/// Prints a JSON result, or a JSON error with exit code 1.
fn print_json(r: Result<Value, String>) -> i32 {
    match r {
        Ok(v) => {
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            0
        }
        Err(e) => {
            println!("{}", json!({"error": e}));
            1
        }
    }
}

fn main() {
    let a = match Args::parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("writepilot-engine: {e}");
            std::process::exit(2);
        }
    };
    let code = match a.mode.as_str() {
        "worker" => match mode_worker(&a) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("writepilot-engine worker: {e}");
                1
            }
        },
        "devices" => print_json(mode_devices(&a)),
        "hardware" => print_json(hardware::detect().and_then(|h| serde_json::to_value(&h).map_err(|e| e.to_string()))),
        "setup" => print_json(mode_setup(&a)),
        m => {
            eprintln!("writepilot-engine: unknown mode {m}: worker | devices | hardware | setup");
            2
        }
    };
    std::process::exit(code);
}
