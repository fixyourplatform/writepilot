//! The engine client: starts the worker process, reads its messages in a thread, and runs the
//! supervision state machine of `writepilot_core::supervisor` in its own thread, which also carries out restarts.
//! The calls of the application (`text`, `rewrite`, `alternatives`, `cancel`) only put a message in a queue and never
//! block: not while the worker starts, not while it restarts, not while it hangs.
//!
//! The death of a worker is seen two ways: end of data in its channel (reader thread) and its process handle (waiter
//! thread). A worker write blocked by a hung worker cannot stall the client: writes go through a writer thread per
//! worker.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use writepilot_core::catalog::PromptFormat;
use writepilot_core::protocol::{WorkerMsg, decode, encode};
use writepilot_core::select::Accelerator;
use writepilot_core::setup::VramNeed;
use writepilot_core::supervisor::{self, Action, EngineState, Event, Request, Status, Supervisor};

use crate::process::{self, Handle};

/// How to start the worker for one accelerator of the ladder.
#[derive(Clone, Debug)]
pub struct Launch {
    pub accelerator: Accelerator,
    /// Directory of the llama.cpp bundle for this accelerator.
    pub lib: PathBuf,
    /// Directory with the CUDA runtime DLLs (CUDA only).
    pub cudart: Option<PathBuf>,
    /// llama.cpp device name (`CUDA0`, `Vulkan1`) or `cpu`.
    pub device: String,
    /// For a card: the video memory that must be free (by the system-wide count) before each launch, restarts
    /// included; not enough skips this step of the ladder with the reason. `None`: no check.
    pub vram: Option<VramNeed>,
}

/// How long the supervision thread waits for a terminated worker to be gone before it starts the next one or ends.
pub const EXIT_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub struct ClientConfig {
    /// `writepilot-engine.exe`.
    pub exe: PathBuf,
    pub model: PathBuf,
    pub format: PromptFormat,
    pub threads: i32,
    pub ctx: u32,
    pub batch: u32,
    /// Time one uninterruptible Rewrite prompt portion may take on this machine.
    pub portion_budget: Duration,
    /// Best first; each failure step goes to the next one.
    pub launches: Vec<Launch>,
    pub supervisor: supervisor::Config,
}

/// Default threads: half of the logical processors, at most 8 (the probe measured 8 threads on a 24-core processor;
/// more threads than physical cores slow llama.cpp down).
pub fn default_threads() -> i32 {
    std::thread::available_parallelism().map(|n| (n.get() / 2).clamp(1, 8) as i32).unwrap_or(4)
}

/// Default time of one Rewrite prompt portion: 110 ms keeps the probe's recommended 128 tokens on the RTX 5080 and
/// 32 tokens on its processor (109 ms measured), and shrinks the portion on slower machines.
pub const DEFAULT_PORTION_BUDGET: Duration = Duration::from_millis(110);

pub use writepilot_core::setup::GPU_THREADS;

impl ClientConfig {
    pub fn new(exe: PathBuf, model: PathBuf, format: PromptFormat, launches: Vec<Launch>) -> ClientConfig {
        let ladder = launches.iter().map(|l| l.accelerator).collect();
        ClientConfig {
            exe,
            model,
            format,
            threads: default_threads(),
            ctx: 4096,
            batch: 512,
            portion_budget: DEFAULT_PORTION_BUDGET,
            launches,
            supervisor: supervisor::Config::new(ladder),
        }
    }

    fn worker_args(&self, launch: &Launch) -> Vec<String> {
        let threads = writepilot_core::setup::worker_threads(&launch.device, self.threads);
        let mut a = vec!["--lib".into(), launch.lib.to_string_lossy().into_owned()];
        if let Some(c) = &launch.cudart {
            a.push("--cudart".into());
            a.push(c.to_string_lossy().into_owned());
        }
        a.extend([
            "--model".into(),
            self.model.to_string_lossy().into_owned(),
            "--device".into(),
            launch.device.clone(),
            "--format".into(),
            match self.format {
                PromptFormat::Turn => "turn".into(),
                PromptFormat::Raw => "raw".into(),
            },
            "--threads".into(),
            threads.to_string(),
            "--ctx".into(),
            self.ctx.to_string(),
            "--batch".into(),
            self.batch.to_string(),
            "--portion-ms".into(),
            self.portion_budget.as_millis().to_string(),
        ]);
        a
    }
}

enum Input {
    Request(u64, Request),
    Cancel(u64),
    Msg(u64, WorkerMsg),
    Gone(u64, String),
    Shutdown,
}

/// A running worker as the supervision thread sees it.
struct Worker {
    process: Arc<Handle>,
    lines: Sender<String>,
}

pub struct Client {
    tx: Sender<Input>,
    events: Receiver<Event>,
    status: Arc<Mutex<Status>>,
    next_id: AtomicU64,
    thread: Option<JoinHandle<()>>,
}

impl Client {
    /// Starts the supervision thread, which launches the first worker at once. Fails only on a configuration error.
    pub fn start(cfg: ClientConfig) -> Result<Client, String> {
        if cfg.launches.is_empty() {
            return Err("no accelerator to launch the engine on".into());
        }
        if cfg.launches.iter().map(|l| l.accelerator).collect::<Vec<_>>() != cfg.supervisor.ladder {
            return Err("the supervisor ladder must list the accelerators of the launches in the same order".into());
        }
        let job = process::kill_on_close_job()?;
        let (tx, rx) = channel();
        let (etx, events) = channel();
        let now = Instant::now();
        let sup = Supervisor::new(cfg.supervisor.clone(), now);
        let status = Arc::new(Mutex::new(sup.status()));
        let thread = {
            let (tx, status) = (tx.clone(), status.clone());
            std::thread::Builder::new()
                .name("engine-supervisor".into())
                .spawn(move || supervise(cfg, sup, job, tx, rx, etx, status))
                .map_err(|e| format!("supervision thread: {e}"))?
        };
        Ok(Client { tx, events, status, next_id: AtomicU64::new(0), thread: Some(thread) })
    }

    fn submit(&self, req: Request) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.tx.send(Input::Request(id, req));
        id
    }

    /// New text in the field: a suggestion request. Returns its id at once.
    pub fn text(&self, typed: &str) -> u64 {
        self.suggest("", typed, writepilot_core::text::MAX_WORDS as u32)
    }

    /// Suggestion after the per-field `stable` start (never cut by the engine), at most `max_words` words.
    pub fn suggest(&self, stable: &str, typed: &str, max_words: u32) -> u64 {
        self.submit(Request::Text { stable: stable.to_string(), typed: typed.to_string(), max_words })
    }

    /// Next-word alternatives at the end of `typed` (a word boundary) after the per-field `stable` start (never cut
    /// by the engine).
    pub fn alternatives(&self, stable: &str, typed: &str, count: u32) -> u64 {
        self.submit(Request::Alts { stable: stable.to_string(), typed: typed.to_string(), count })
    }

    /// Scores of `words` right after `typed` under the per-field `stable` start: a typo's candidates.
    pub fn score(&self, stable: &str, typed: &str, words: &[String]) -> u64 {
        self.submit(Request::Score { stable: stable.to_string(), typed: typed.to_string(), words: words.to_vec() })
    }

    pub fn rewrite(&self, instruction: &str, text: &str, max_tokens: u32) -> u64 {
        self.submit(Request::Rewrite { instruction: instruction.to_string(), text: text.to_string(), max_tokens })
    }

    pub fn cancel(&self, id: u64) {
        let _ = self.tx.send(Input::Cancel(id));
    }

    /// Words, tokens, alternatives, request endings and engine states, in order.
    pub fn events(&self) -> &Receiver<Event> {
        &self.events
    }

    /// Snapshot for the diagnostics screen.
    pub fn status(&self) -> Status {
        self.status.lock().map(|s| s.clone()).unwrap_or_else(|e| e.into_inner().clone())
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.tx.send(Input::Shutdown);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// How often the supervision thread checks for a start timeout or a hang when nothing arrives.
const TICK: Duration = Duration::from_millis(25);

fn supervise(
    cfg: ClientConfig,
    mut sup: Supervisor,
    job: Handle,
    tx: Sender<Input>,
    rx: Receiver<Input>,
    events: Sender<Event>,
    status: Arc<Mutex<Status>>,
) {
    let mut workers: HashMap<u64, Worker> = HashMap::new();
    let run = |actions: Vec<Action>, sup: &mut Supervisor, workers: &mut HashMap<u64, Worker>| {
        let mut todo = std::collections::VecDeque::from(actions);
        while let Some(a) = todo.pop_front() {
            match a {
                Action::Launch { generation, accelerator } => {
                    let launch = cfg.launches.iter().find(|l| l.accelerator == accelerator).expect("ladder entries come from the launches");
                    // When the counter cannot be read the worker starts anyway: its load fails or the speed probe
                    // shows the card is busy.
                    let refused = launch.vram.and_then(|need| crate::hardware::adapter_dedicated_used(need.luid).ok().and_then(|used| need.check(used).err()));
                    if let Some(reason) = refused {
                        todo.extend(sup.launch_refused(generation, &reason, Instant::now()));
                        continue;
                    }
                    match start_worker(&cfg, launch, generation, &job, &tx) {
                        Ok(w) => {
                            workers.insert(generation, w);
                        }
                        Err(e) => todo.extend(sup.launch_failed(generation, &e, Instant::now())),
                    }
                }
                Action::Kill { generation } => {
                    if let Some(w) = workers.remove(&generation) {
                        process::terminate_and_wait(&w.process, EXIT_WAIT);
                    }
                }
                Action::Send { generation, msg } => {
                    if let Some(w) = workers.get(&generation) {
                        let _ = w.lines.send(encode(&msg));
                    }
                }
                Action::Emit(e) => {
                    // The snapshot first: whoever receives a state event finds that state (or a later one) in
                    // `status()`; otherwise a caller woken by "ready" could still read "starting".
                    if let Ok(mut s) = status.lock() {
                        *s = sup.status();
                    }
                    let _ = events.send(e);
                }
            }
        }
    };
    let first = sup.start(Instant::now());
    run(first, &mut sup, &mut workers);
    loop {
        let actions = match rx.recv_timeout(TICK) {
            Ok(Input::Request(id, req)) => sup.request(id, req, Instant::now()),
            Ok(Input::Cancel(id)) => sup.cancel(id),
            Ok(Input::Msg(g, m)) => sup.worker_message(g, m, Instant::now()),
            Ok(Input::Gone(g, what)) => sup.worker_gone(g, &what, Instant::now()),
            Ok(Input::Shutdown) | Err(RecvTimeoutError::Disconnected) => {
                let a = sup.shutdown(Instant::now());
                run(a, &mut sup, &mut workers);
                if let Ok(mut s) = status.lock() {
                    *s = sup.status();
                }
                return;
            }
            Err(RecvTimeoutError::Timeout) => Vec::new(),
        };
        run(actions, &mut sup, &mut workers);
        let ticked = sup.tick(Instant::now());
        run(ticked, &mut sup, &mut workers);
        if let EngineState::Stopped { .. } = sup.status().state {
            for (_, w) in workers.drain() {
                process::terminate_and_wait(&w.process, EXIT_WAIT);
            }
        }
        if let Ok(mut s) = status.lock() {
            *s = sup.status();
        }
    }
}

/// Starts one worker and its reader, writer and waiter threads; all of them report to the supervision thread under
/// the worker's generation.
fn start_worker(cfg: &ClientConfig, launch: &Launch, generation: u64, job: &Handle, tx: &Sender<Input>) -> Result<Worker, String> {
    let spawned = process::spawn_worker(&cfg.exe, &cfg.worker_args(launch), job)?;
    let process = Arc::new(spawned.process);
    // A worker whose threads could not all be created is unreachable: terminate it now rather than leave it to the
    // job object at application exit.
    let started = threads(spawned.to_worker, spawned.from_worker, &process, generation, tx);
    match started {
        Ok(lines) => Ok(Worker { process, lines }),
        Err(e) => {
            process::terminate_and_wait(&process, EXIT_WAIT);
            Err(format!("worker threads: {e}"))
        }
    }
}

fn threads(to_worker: std::fs::File, from_worker: std::fs::File, process: &Arc<Handle>, generation: u64, tx: &Sender<Input>) -> Result<Sender<String>, String> {
    let (lines, lines_rx) = channel::<String>();
    {
        let mut file = to_worker;
        std::thread::Builder::new()
            .name(format!("engine-writer-{generation}"))
            .spawn(move || {
                for mut line in lines_rx {
                    line.push('\n');
                    if file.write_all(line.as_bytes()).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
    }
    {
        let (file, tx) = (from_worker, tx.clone());
        std::thread::Builder::new()
            .name(format!("engine-reader-{generation}"))
            .spawn(move || {
                for line in BufReader::new(file).lines() {
                    let Ok(line) = line else { break };
                    match decode::<WorkerMsg>(&line) {
                        Ok(m) => {
                            if tx.send(Input::Msg(generation, m)).is_err() {
                                return;
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Input::Gone(generation, format!("sent a malformed message ({e})")));
                            return;
                        }
                    }
                }
                let _ = tx.send(Input::Gone(generation, "closed its channel".into()));
            })
            .map_err(|e| e.to_string())?;
    }
    {
        let (process, tx) = (process.clone(), tx.clone());
        std::thread::Builder::new()
            .name(format!("engine-waiter-{generation}"))
            .spawn(move || {
                let code = process::wait(&process);
                let _ = tx.send(Input::Gone(generation, format!("process exited with code {code:#x}")));
            })
            .map_err(|e| e.to_string())?;
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn threads_arg(threads: i32, device: &str) -> String {
        let launch = Launch { accelerator: Accelerator::Cuda, lib: PathBuf::from("lib"), cudart: None, device: device.into(), vram: None };
        let mut config = ClientConfig::new(PathBuf::from("engine"), PathBuf::from("model.gguf"), PromptFormat::Turn, vec![launch.clone()]);
        config.threads = threads;
        let args = config.worker_args(&launch);
        let i = args.iter().position(|a| a == "--threads").expect("--threads");
        args[i + 1].clone()
    }

    #[test]
    fn a_worker_on_a_card_runs_at_most_gpu_threads() {
        assert_eq!(threads_arg(8, "CUDA0"), "2");
        assert_eq!(threads_arg(8, "Vulkan1"), "2");
        assert_eq!(threads_arg(1, "CUDA0"), "1");
        assert_eq!(threads_arg(8, "cpu"), "8");
        assert_eq!(threads_arg(8, "CPU"), "8");
    }
}
