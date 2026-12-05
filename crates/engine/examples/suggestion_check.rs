//! Runs only explicit synthetic fixtures through a chosen production worker, without desktop/input access.
//!
//! suggestion_check --exe writepilot-engine.exe --lib DIR --model FILE --cases FILE --out FILE
//!                  [--accel cpu|cuda|vulkan] [--device cpu|CUDA0|Vulkan0] [--cudart DIR]
//!                  [--format turn|raw] [--threads N]
//! Use --cases - to read stdin and --out - for flushed JSONL report snapshots on stdout.
//!
//! Use the same runner and cases with the old release worker and the new worker to compare their real prompt
//! assembly. Each request is bounded to 30 s; startup to 120 s. JSON keeps all raw synthetic Word events and the
//! terminal result, including empty answers and refusals. Literal echo/format checks are observations, not a semantic
//! verdict: translated or paraphrased instructions and continuation relevance need a reading of the actual output.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};
use writepilot_core::catalog::PromptFormat;
use writepilot_core::prompt::{self, Context};
use writepilot_core::protocol::Outcome;
use writepilot_core::rewrite::{self, Action, RewriteContext};
use writepilot_core::select::Accelerator;
use writepilot_core::supervisor::{EngineState, Event};
use writepilot_engine::client::{Client, ClientConfig, Launch};

#[path = "suggestion_check/capture.rs"]
mod capture;

#[derive(Deserialize, Default)]
#[serde(default)]
struct CaseContext {
    instructions: String,
    app_instructions: String,
    language: String,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    #[serde(default)]
    mode: String,
    /// Explicit action still uses the production builder; useful for tone and translation fixtures.
    #[serde(default)]
    production_action: Option<Action>,
    /// Frozen production request or a declared prompt experiment, only in the synthetic fixture format.
    #[serde(default)]
    request: Option<rewrite::RewriteRequest>,
    context: CaseContext,
    #[serde(default)]
    after: String,
    typed: String,
    max_words: u32,
    stable: String,
}

#[derive(Deserialize)]
struct Cases {
    synthetic: bool,
    cases: Vec<Case>,
}

fn arguments() -> Result<BTreeMap<String, String>, String> {
    let mut args = BTreeMap::new();
    let mut input = std::env::args().skip(1);
    while let Some(key) = input.next() {
        if ![
            "--exe",
            "--lib",
            "--model",
            "--cases",
            "--out",
            "--accel",
            "--device",
            "--cudart",
            "--format",
            "--threads",
        ]
        .contains(&key.as_str())
        {
            return Err(format!("unknown argument {key}"));
        }
        let value = input
            .next()
            .ok_or_else(|| format!("missing value for {key}"))?;
        if args.insert(key.clone(), value).is_some() {
            return Err(format!("duplicate argument {key}"));
        }
    }
    Ok(args)
}

fn required<'a>(args: &'a BTreeMap<String, String>, name: &str) -> Result<&'a str, String> {
    args.get(name)
        .map(String::as_str)
        .ok_or_else(|| format!("{name} is required"))
}

fn save(path: &Path, report: &Value) -> Result<(), String> {
    capture::save_report(path, report, &mut std::io::stdout().lock(), |path, bytes| {
        std::fs::write(path, bytes)
    })
    .map_err(|e| format!("write {}: {e}", path.display()))
}

fn wait_ready(client: &Client) -> Result<Value, String> {
    let started = Instant::now();
    let mut pulse = Instant::now();
    while started.elapsed() < Duration::from_secs(120) {
        match client.events().recv_timeout(Duration::from_secs(1)) {
            Ok(Event::State(EngineState::Ready { info, .. })) => return Ok(json!(info)),
            Ok(Event::State(
                EngineState::Restarting { reason, .. } | EngineState::Stopped { reason },
            )) => return Err(reason),
            Err(RecvTimeoutError::Disconnected) => {
                return Err("engine channel closed during startup".into());
            }
            _ => {}
        }
        if pulse.elapsed() >= Duration::from_secs(10) {
            eprintln!(
                "suggestion_check: waiting for model ({} s)",
                started.elapsed().as_secs()
            );
            pulse = Instant::now();
        }
    }
    Err("engine startup exceeded 120 s".into())
}

fn run_case(client: &Client, case: &Case, piped: bool) -> Value {
    let request = rewrite_request(case).expect("fixtures checked before starting worker");
    let id = match &request {
        Some(r) => client.rewrite(&r.instruction, &r.text, r.local_max_tokens),
        None => client.suggest(&case.stable, &case.typed, case.max_words),
    };
    let limit = if request.is_some() { 120 } else { 30 };
    let started = Instant::now();
    let mut pulse = Instant::now();
    let mut words = Vec::new();
    let (status, final_text, error) = loop {
        let left = Duration::from_secs(limit).saturating_sub(started.elapsed());
        if left.is_zero() {
            client.cancel(id);
            break (
                "timeout",
                String::new(),
                Some(format!("request exceeded {limit} s")),
            );
        }
        match client
            .events()
            .recv_timeout(left.min(Duration::from_secs(1)))
        {
            Ok(Event::Word { id: received, text }) if received == id => {
                words.push(json!({"elapsed_ms": started.elapsed().as_millis(), "text": text}));
            }
            Ok(Event::Token { id: received, text }) if received == id => {
                words.push(json!({"elapsed_ms": started.elapsed().as_millis(), "token": text}));
            }
            Ok(Event::Finished {
                id: received,
                outcome,
            }) if received == id => match outcome {
                Outcome::Done { text } => break ("done", text, None),
                Outcome::Error(message) => break ("error", String::new(), Some(message)),
                Outcome::Cancelled => break ("cancelled", String::new(), None),
                Outcome::Superseded => break ("superseded", String::new(), None),
            },
            Ok(Event::State(
                EngineState::Restarting { reason, .. } | EngineState::Stopped { reason },
            )) => {
                break ("engine_failed", String::new(), Some(reason));
            }
            Err(RecvTimeoutError::Disconnected) => {
                break (
                    "disconnected",
                    String::new(),
                    Some("engine channel closed".into()),
                );
            }
            _ => {}
        }
        if pulse.elapsed() >= Duration::from_secs(10) {
            eprintln!(
                "suggestion_check: {} ({} s)",
                if piped { "request running" } else { &case.name },
                started.elapsed().as_secs()
            );
            pulse = Instant::now();
        }
    };
    let (status, final_text, error, words) = capture::protect(status, final_text, error, words);
    let instructions = case
        .stable
        .split_once(prompt::INSTRUCTIONS_END)
        .map_or("", |(own, _)| own);
    let validation = (status == "done" && request.is_none())
        .then(|| format!("{:?}", prompt::validate_completion(&final_text).err()));
    let cleaned = request.as_ref().map(|_| {
        let action = case.production_action.clone().unwrap_or(Action::Improve);
        let mut reply = rewrite::reply::Reply::for_action(&case.typed, &action);
        reply.finish(Some(&final_text));
        reply.text().to_string()
    });
    json!({
        "name": case.name, "mode": case.mode, "status": status, "elapsed_ms": started.elapsed().as_millis(),
        "request": request,
        "typed": case.typed, "stable": case.stable, "max_words": case.max_words,
        "words": words, "text": final_text, "error": error,
        "clean_text": cleaned,
        "empty": status == "done" && final_text.trim().is_empty(),
        "validation_rejection": validation,
        "literal_instruction_echo": status == "done" && request.is_none() && prompt::instruction_echo_start(instructions, &final_text).is_some(),
    })
}

fn rewrite_request(case: &Case) -> Result<Option<rewrite::RewriteRequest>, String> {
    if let Some(request) = &case.request {
        if request.instruction.trim().is_empty() || request.text.trim().is_empty()
            || request.local_max_tokens == 0 || request.local_max_tokens > rewrite::MAX_OUTPUT_TOKENS
        {
            return Err("invalid explicit synthetic Rewrite request".into());
        }
        return Ok(Some(request.clone()));
    }
    let action = if let Some(action) = &case.production_action {
        action.clone()
    } else {
        match case.mode.as_str() {
            "" | "suggestion" => return Ok(None),
            "rewrite-improve" => Action::Improve,
            "rewrite-fix" => Action::Fix,
            other => return Err(format!("unknown fixture mode {other}")),
        }
    };
    let ctx = RewriteContext {
        instructions: case.context.instructions.clone(),
        app_instructions: case.context.app_instructions.clone(),
        language: case.context.language.clone(),
        ..RewriteContext::default()
    };
    rewrite::build(&case.typed, &action, &ctx)
        .map(Some)
        .map_err(|e| format!("invalid rewrite fixture: {e:?}"))
}

fn run() -> Result<(), String> {
    let args = arguments()?;
    let case_path = Path::new(required(&args, "--cases")?);
    let out = Path::new(required(&args, "--out")?);
    let piped = capture::is_pipe(case_path) || capture::is_pipe(out);
    let input = capture::read_fixture(case_path, &mut std::io::stdin().lock(), |path| {
        std::fs::read(path)
    }).map_err(|e| e.to_string())?;
    let cases: Cases = serde_json::from_slice(&input)
        .map_err(|e| capture::fixture_error(&e, piped))?;
    if !cases.synthetic || cases.cases.is_empty() {
        return Err("this runner requires a nonempty synthetic fixture".into());
    }
    for case in &cases.cases {
        let ctx = Context {
            instructions: case.context.instructions.clone(),
            app_instructions: case.context.app_instructions.clone(),
            language: case.context.language.clone(),
            ..Context::default()
        };
        if rewrite_request(case).map_err(|e| {
            if piped { "invalid piped Rewrite fixture".to_string() } else { e }
        })?.is_some() {
            continue;
        }
        if prompt::stable_part(&ctx, &case.after) != case.stable
            || ![3, 6, 12].contains(&case.max_words)
            || case.typed.trim().is_empty()
        {
            return Err(if piped { "invalid piped suggestion fixture".to_string() } else { format!(
                "invalid synthetic case {}: stable must match Context and document must be nonempty",
                case.name
            ) });
        }
    }
    let (accelerator, default_device) = match args.get("--accel").map_or("cpu", String::as_str) {
        "cpu" => (Accelerator::Cpu, "cpu"),
        "cuda" => (Accelerator::Cuda, "CUDA0"),
        "vulkan" => (Accelerator::Vulkan, "Vulkan0"),
        other => return Err(format!("unknown accelerator {other}")),
    };
    let format = match args.get("--format").map_or("turn", String::as_str) {
        "turn" => PromptFormat::Turn,
        "raw" => PromptFormat::Raw,
        other => return Err(format!("unknown prompt format {other}")),
    };
    let launch = Launch {
        accelerator,
        lib: PathBuf::from(required(&args, "--lib")?),
        cudart: args.get("--cudart").map(PathBuf::from),
        device: args
            .get("--device")
            .cloned()
            .unwrap_or_else(|| default_device.into()),
        vram: None,
    };
    let mut config = ClientConfig::new(
        PathBuf::from(required(&args, "--exe")?),
        PathBuf::from(required(&args, "--model")?),
        format,
        vec![launch],
    );
    if let Some(threads) = args.get("--threads") {
        config.threads = threads
            .parse::<i32>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or("--threads must be positive")?;
    }
    let mut report = json!({"synthetic": true, "worker": required(&args, "--exe")?, "model": required(&args, "--model")?,
        "accelerator": format!("{accelerator:?}"), "format": format!("{format:?}"), "cases": [], "complete": false});
    save(out, &report)?;
    let client = Client::start(config)?;
    match wait_ready(&client) {
        Ok(info) => report["ready"] = info,
        Err(reason) => {
            report["startup_error"] = json!(reason);
            save(out, &report)?;
            return Err("engine startup failed; see report".into());
        }
    }
    for (index, case) in cases.cases.iter().enumerate() {
        let result = run_case(&client, case, piped);
        let done = result["status"] == "done";
        if piped {
            eprintln!("suggestion_check: case {} {} ({} ms)", index + 1, result["status"], result["elapsed_ms"]);
        } else { eprintln!(
            "suggestion_check: {} {} ({} ms)",
            case.name, result["status"], result["elapsed_ms"]
        ); }
        report["cases"]
            .as_array_mut()
            .expect("report cases array")
            .push(result);
        save(out, &report)?;
        if !done {
            return Err(if capture::is_pipe(out) { "case did not finish; partial report emitted" } else { "case did not finish; partial report saved" }.into());
        }
    }
    report["complete"] = json!(true);
    save(out, &report)
}

fn main() {
    if let Err(error) = run() {
        eprintln!("suggestion_check: {error}");
        std::process::exit(1);
    }
}
