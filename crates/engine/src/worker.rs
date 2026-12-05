//! The engine worker process (`writepilot-engine worker`).
//!
//! One thread owns llama.cpp. A reader thread parses the client's messages into a queue and keeps two shared marks
//! the generating thread can see without the queue: the newest text id and the cancelled ids. The main loop: a new
//! text is served first (a suggestion), then alternatives, otherwise one portion of the running Rewrite, and the queue
//! is checked again. A text superseded by a newer one stops at the next word boundary with `superseded`.
//!
//! The user's text never goes to a log: the worker writes to stderr only while loading (llama.cpp warnings, file and
//! device names) and numbers.

use std::collections::HashSet;
use std::ffi::{c_char, c_void};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use writepilot_core::catalog::PromptFormat;
use writepilot_core::supervisor::ComputeFailures;
use writepilot_core::portion::{CPU_MAX_PORTION, GPU_MAX_PORTION, rewrite_portion};
use writepilot_core::protocol::{ClientMsg, PROTOCOL_VERSION, ReadyInfo, WorkerMsg, decode, encode};

use crate::ffi::{self, Token};
use crate::model::{self, Engine, Head, Loaded, ModelOptions, RewriteJob, Step};

#[derive(Clone, Debug)]
pub struct WorkerOptions {
    pub lib: PathBuf,
    pub cudart: Option<PathBuf>,
    pub model: PathBuf,
    /// llama.cpp device name (`CUDA0`, `Vulkan1`) or `cpu`.
    pub device: String,
    pub format: PromptFormat,
    pub threads: i32,
    pub ctx: u32,
    pub batch: u32,
    /// Time one uninterruptible Rewrite prompt portion may take (`portion::rewrite_portion`).
    pub portion_budget: Duration,
}

/// After `ready` llama.cpp log lines are dropped: during work they could quote text being processed.
static QUIET: AtomicBool = AtomicBool::new(false);

unsafe extern "C" fn log_callback(level: i32, text: *const c_char, _user: *mut c_void) {
    // ggml log levels: 3 = warning, 4 = error
    if level >= 3 && level <= 4 && !QUIET.load(Ordering::Relaxed) {
        let _ = write!(std::io::stderr(), "[llama] {}", ffi::cstr(text));
    }
}

fn note(line: &str) {
    let _ = writeln!(std::io::stderr(), "writepilot-engine worker {}: {line}", std::process::id());
}

/// Writes messages to the client; remembers a failed write (the client is gone).
struct Out {
    file: File,
    broken: AtomicBool,
}

impl Out {
    fn send(&self, msg: &WorkerMsg) -> bool {
        if self.broken.load(Ordering::Relaxed) {
            return false;
        }
        let mut line = encode(msg);
        line.push('\n');
        let ok = (&self.file).write_all(line.as_bytes()).is_ok();
        if !ok {
            self.broken.store(true, Ordering::Relaxed);
        }
        ok
    }

    fn ok(&self) -> bool {
        !self.broken.load(Ordering::Relaxed)
    }
}

enum Input {
    Msg(ClientMsg),
    Bad(String),
}

/// Marks shared between the reader thread and the generating thread.
#[derive(Default)]
struct Marks {
    newest_text: AtomicU64,
    cancelled: Mutex<HashSet<u64>>,
}

impl Marks {
    fn is_cancelled(&self, id: u64) -> bool {
        self.cancelled.lock().map(|s| s.contains(&id)).unwrap_or(false)
    }

    fn forget(&self, id: u64) {
        if let Ok(mut s) = self.cancelled.lock() {
            s.remove(&id);
        }
    }
}

fn reader(input: File, marks: Arc<Marks>, tx: std::sync::mpsc::Sender<Input>) {
    for line in BufReader::new(input).lines() {
        let Ok(line) = line else { break };
        let item = match decode::<ClientMsg>(&line) {
            Ok(m) => {
                match &m {
                    ClientMsg::Text { id, .. } => {
                        marks.newest_text.fetch_max(*id, Ordering::SeqCst);
                    }
                    ClientMsg::Cancel { id } => {
                        if let Ok(mut s) = marks.cancelled.lock() {
                            s.insert(*id);
                        }
                    }
                    _ => {}
                }
                Input::Msg(m)
            }
            Err(e) => Input::Bad(e),
        };
        if tx.send(item).is_err() {
            break;
        }
    }
}

/// Warm-up figures for `ready`.
struct Warm {
    prompt_tokens_per_s: f64,
    max_chunk_ms: f64,
}

/// Batch sizes compiled at warm-up. Vulkan builds a pipeline per batch shape on first use (pauses of 1–9 s in the
/// probe); the processor has nothing to compile, so there only the sizes up to one Rewrite portion are run.
fn warm_sizes(n_batch: usize, cap: usize) -> Vec<usize> {
    let mut v: Vec<usize> = [1, 2, 3, 4, 8, 16, 32, 64, 128, 256, 512, 1024, 2048].into_iter().filter(|&n| n <= cap).collect();
    if cap == n_batch && !v.contains(&n_batch) {
        v.push(n_batch);
    }
    v
}

fn decode_filler(e: &mut Engine, filler: &[Token], n: usize) -> Result<Duration, String> {
    e.reset();
    let items: Vec<_> = (0..n).map(|i| (filler[i], i as i32, 0, i + 1 == n)).collect();
    let t = Instant::now();
    e.decode(&items)?;
    e.synchronize();
    let took = t.elapsed();
    // the filler is not tracked as cached text: leave the memory empty for the engine's own bookkeeping
    e.reset();
    Ok(took)
}

/// Runs batches of typical sizes through both contexts, measures the prompt reading speed of the Rewrite context and
/// makes two suggestions; every context is empty afterwards.
fn warm_up(m: &mut Loaded, head: &Head, gpu: bool) -> Result<Warm, String> {
    let n_batch = m.suggest.n_batch();
    let sample = "The weather was calm that morning, and the team met early to go through the plan for the week. ";
    let mut filler = m.suggest.tokenize(sample, false, false);
    while filler.len() < n_batch {
        filler.extend_from_within(..filler.len().min(n_batch - filler.len()));
    }
    let cap = if gpu { GPU_MAX_PORTION } else { CPU_MAX_PORTION } as usize;
    let sizes = warm_sizes(n_batch, if gpu { n_batch } else { cap.min(n_batch) });
    for e in [&mut m.suggest, &mut m.rewrite] {
        for &n in &sizes {
            decode_filler(e, &filler, n)?;
        }
    }
    let portion = cap.min(n_batch);
    let t = decode_filler(&mut m.rewrite, &filler, portion)?;
    let prompt_tokens_per_s = portion as f64 / t.as_secs_f64().max(1e-6);
    // the longest uninterruptible piece is one full batch of a long suggestion prompt; a full batch reads faster per
    // token than a portion, so this estimate is on the long side
    let max_chunk_ms = n_batch as f64 / prompt_tokens_per_s * 1000.0;
    m.suggest.suggest(head, "Hello, I wanted to ask", true)?;
    m.suggest.suggest(head, "Hello, I wanted to ask you", true)?;
    m.suggest.reset();
    m.rewrite.reset();
    Ok(Warm { prompt_tokens_per_s, max_chunk_ms })
}

/// Serves the client on `input`/`output` until it goes away. Returns an error if the model cannot be loaded (after
/// reporting it to the client).
pub fn run(opts: &WorkerOptions, input: File, output: File) -> Result<(), String> {
    let out = Out { file: output, broken: AtomicBool::new(false) };
    out.send(&WorkerMsg::Hello { version: PROTOCOL_VERSION, pid: std::process::id() });
    let loaded = load(opts);
    let (mut m, head, info) = match loaded {
        Ok(v) => v,
        Err(e) => {
            out.send(&WorkerMsg::Error { id: None, message: e.clone() });
            return Err(e);
        }
    };
    let portion = info.portion_tokens as usize;
    note(&format!(
        "ready on {}: model {:.0} ms, warm-up {:.0} ms, prompt {:.0} tokens/s, portion {portion}",
        info.device, info.model_load_ms, info.warmup_ms, info.prompt_tokens_per_s
    ));
    QUIET.store(true, Ordering::Relaxed);
    if !out.send(&WorkerMsg::Ready(info)) {
        return Ok(());
    }
    let marks = Arc::new(Marks::default());
    let (tx, rx) = channel();
    {
        let marks = marks.clone();
        std::thread::spawn(move || reader(input, marks, tx));
    }
    serve(&mut m, &head, portion, &marks, &rx, &out);
    Ok(())
}

fn load(opts: &WorkerOptions) -> Result<(Loaded, Head, ReadyInfo), String> {
    let api = ffi::bundle(&opts.lib, opts.cudart.as_deref(), Some(log_callback))?;
    let device = model::device_index(api, &opts.device)?;
    let mo = ModelOptions { device, n_ctx: opts.ctx, n_batch: opts.batch, n_threads: opts.threads };
    let mut m = model::load(api, &opts.model, &mo)?;
    let name = opts.model.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let head = model::head(&m.suggest, opts.format, &name);
    let gpu = device.is_some();
    let t = Instant::now();
    let warm = warm_up(&mut m, &head, gpu)?;
    let info = ReadyInfo {
        device: opts.device.clone(),
        gpu,
        model_load_ms: m.model_load.as_secs_f64() * 1000.0,
        warmup_ms: t.elapsed().as_secs_f64() * 1000.0,
        prompt_tokens_per_s: warm.prompt_tokens_per_s,
        max_chunk_ms: warm.max_chunk_ms,
        portion_tokens: rewrite_portion(gpu, warm.prompt_tokens_per_s, opts.portion_budget),
        n_ctx: m.suggest.n_ctx as u32,
    };
    Ok((m, head, info))
}

#[derive(Default)]
struct Queue {
    text: Option<(u64, String, String, u32)>,
    alts: Option<(u64, String, String, u32)>,
    score: Option<(u64, String, String, Vec<String>)>,
    rewrite: Option<(u64, RewriteJob)>,
}

impl Queue {
    fn idle(&self) -> bool {
        self.text.is_none() && self.alts.is_none() && self.score.is_none() && self.rewrite.is_none()
    }
}

fn accept(q: &mut Queue, m: &mut Loaded, head: &Head, portion: usize, marks: &Marks, out: &Out, input: Input) {
    let msg = match input {
        Input::Msg(msg) => msg,
        Input::Bad(e) => {
            out.send(&WorkerMsg::Error { id: None, message: e });
            return;
        }
    };
    match msg {
        ClientMsg::Text { id, stable, typed, max_words } => {
            if let Some((old, ..)) = q.text.replace((id, stable, typed, max_words)) {
                out.send(&WorkerMsg::Superseded { id: old });
            }
        }
        ClientMsg::Alts { id, stable, typed, count } => {
            if let Some((old, ..)) = q.alts.replace((id, stable, typed, count)) {
                out.send(&WorkerMsg::Superseded { id: old });
            }
        }
        ClientMsg::Score { id, stable, typed, words } => {
            if let Some((old, ..)) = q.score.replace((id, stable, typed, words)) {
                out.send(&WorkerMsg::Superseded { id: old });
            }
        }
        ClientMsg::Rewrite { id, instruction, text, max_tokens } => {
            // a base model does not rewrite: the window shows why, nothing is computed
            let job = match head.rewrite_refusal {
                Some(why) => Err(why.to_string()),
                None => model::rewrite_prompt(&m.rewrite, &instruction, &text)
                    .and_then(|p| RewriteJob::new(&m.rewrite, p, portion, max_tokens as usize)),
            };
            match job {
                Err(e) => {
                    out.send(&WorkerMsg::Error { id: Some(id), message: e });
                }
                Ok(job) => {
                    if let Some((old, mut running)) = q.rewrite.replace((id, job)) {
                        running.cancel(&mut m.rewrite);
                        out.send(&WorkerMsg::Superseded { id: old });
                    }
                }
            }
        }
        ClientMsg::Cancel { id } => {
            if q.text.as_ref().is_some_and(|(t, ..)| *t == id) {
                q.text = None;
                out.send(&WorkerMsg::Cancelled { id });
            } else if q.alts.as_ref().is_some_and(|(a, ..)| *a == id) {
                q.alts = None;
                out.send(&WorkerMsg::Cancelled { id });
            } else if q.score.as_ref().is_some_and(|(s, ..)| *s == id) {
                q.score = None;
                out.send(&WorkerMsg::Cancelled { id });
            } else if q.rewrite.as_ref().is_some_and(|(r, _)| *r == id) {
                if let Some((_, mut job)) = q.rewrite.take() {
                    job.cancel(&mut m.rewrite);
                }
                out.send(&WorkerMsg::Cancelled { id });
            }
            marks.forget(id);
        }
    }
}

fn serve(m: &mut Loaded, head: &Head, portion: usize, marks: &Marks, rx: &Receiver<Input>, out: &Out) {
    let mut q = Queue::default();
    let mut failures = ComputeFailures::default();
    while out.ok() {
        if q.idle() {
            match rx.recv() {
                Ok(input) => accept(&mut q, m, head, portion, marks, out, input),
                Err(_) => return, // the client closed its channel
            }
        }
        loop {
            match rx.try_recv() {
                Ok(input) => accept(&mut q, m, head, portion, marks, out, input),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
            }
        }
        let result: Option<Result<(), String>> = if let Some((id, stable, typed, max_words)) = q.text.take() {
            Some(suggestion(m, head, id, &stable, &typed, max_words as usize, marks, out))
        } else if let Some((id, stable, typed, words)) = q.score.take() {
            // after a suggestion: the suggestion never waits for a typo's scores
            let r = m.suggest.score(head, &stable, &typed, &words, &mut || {
                out.send(&WorkerMsg::Alive { id });
            });
            Some(match r {
                Ok(logprobs) => {
                    out.send(&WorkerMsg::Scores { id, logprobs });
                    out.send(&WorkerMsg::Done { id, text: String::new() });
                    Ok(())
                }
                Err(message) => {
                    out.send(&WorkerMsg::Error { id: Some(id), message: message.clone() });
                    Err(message)
                }
            })
        } else if let Some((id, stable, typed, count)) = q.alts.take() {
            let r = m.suggest.alternatives(head, &stable, &typed, count as usize, &mut || {
                out.send(&WorkerMsg::Alive { id });
            });
            Some(match r {
                Ok(words) => {
                    out.send(&WorkerMsg::Alts { id, words });
                    out.send(&WorkerMsg::Done { id, text: String::new() });
                    Ok(())
                }
                Err(message) => {
                    out.send(&WorkerMsg::Error { id: Some(id), message: message.clone() });
                    Err(message)
                }
            })
        } else if let Some((id, mut job)) = q.rewrite.take() {
            match job.step(&mut m.rewrite) {
                Ok(Step::Prompt) => {
                    out.send(&WorkerMsg::Alive { id });
                    q.rewrite = Some((id, job));
                    None
                }
                Ok(Step::Text(text)) => {
                    out.send(&if text.is_empty() { WorkerMsg::Alive { id } } else { WorkerMsg::Token { id, text } });
                    q.rewrite = Some((id, job));
                    None
                }
                Ok(Step::Finished(text)) => {
                    if !text.is_empty() {
                        out.send(&WorkerMsg::Token { id, text });
                    }
                    out.send(&WorkerMsg::Done { id, text: job.text().to_string() });
                    Some(Ok(()))
                }
                Ok(Step::Bound(text)) => {
                    // the device works: the variant is too long, which is not a failure of the computation; the
                    // pieces stay whole for whoever shows them, the ending says it is not a variant
                    if !text.is_empty() {
                        out.send(&WorkerMsg::Token { id, text });
                    }
                    out.send(&WorkerMsg::Error { id: Some(id), message: writepilot_core::portion::VARIANT_CUT.into() });
                    Some(Ok(()))
                }
                Err(message) => {
                    out.send(&WorkerMsg::Error { id: Some(id), message: message.clone() });
                    Some(Err(message))
                }
            }
        } else {
            None
        };
        // A device that fails every computation must not stay "ready": the worker leaves, the client restarts it
        // and steps down after repeated failures.
        if let Some(reason) = result.and_then(|r| failures.record(r.as_ref().map(|_| ()).map_err(String::as_str))) {
            out.send(&WorkerMsg::Error { id: None, message: reason });
            return;
        }
    }
}

/// Computes one suggestion and sends its messages; `Err` with the message when the computation failed.
#[allow(clippy::too_many_arguments)]
fn suggestion(m: &mut Loaded, head: &Head, id: u64, stable: &str, typed: &str, max_words: usize, marks: &Marks, out: &Out) -> Result<(), String> {
    if marks.is_cancelled(id) {
        out.send(&WorkerMsg::Cancelled { id });
        marks.forget(id);
        return Ok(());
    }
    if marks.newest_text.load(Ordering::SeqCst) > id {
        out.send(&WorkerMsg::Superseded { id });
        return Ok(());
    }
    let r = m.suggest.suggest_with(
        head,
        stable,
        typed,
        max_words,
        true,
        &mut |text| out.send(&WorkerMsg::Word { id, text: text.to_string() }) && marks.newest_text.load(Ordering::SeqCst) == id && !marks.is_cancelled(id),
        &mut || {
            out.send(&WorkerMsg::Alive { id });
        },
    );
    let reply = match r {
        Ok(s) if s.stopped && marks.is_cancelled(id) => {
            marks.forget(id);
            WorkerMsg::Cancelled { id }
        }
        Ok(s) if s.stopped => WorkerMsg::Superseded { id },
        Ok(s) => WorkerMsg::Done { id, text: s.text },
        Err(message) => {
            out.send(&WorkerMsg::Error { id: Some(id), message: message.clone() });
            return Err(message);
        }
    };
    out.send(&reply);
    Ok(())
}
