//! Supervision of the engine worker process as a state machine without threads and without Windows. Time comes in as a parameter, so the tests drive it with a fake clock; the engine client runs
//! it in its supervision thread and carries out the [`Action`]s it returns.
//!
//! - States: starting, ready, restarting, stopped ([`EngineState`]).
//! - Every launch has a number (generation); messages of an earlier launch are dropped, so a word read from the old
//!   process never lands in the new document.
//! - Requests get ids from the caller. Each request ends with exactly one [`Event::Finished`]. Words of a text that is
//!   no longer the newest are dropped, and its `done` is reported as superseded.
//! - Hang: a request is unfinished and the worker sent no message at all for longer than the threshold. Not the age of
//!   the oldest request: a superseded request ends with its own message, and a long Rewrite sends `alive` between
//!   portions.
//! - While the worker is starting or restarting only the newest text is kept; after `ready` exactly one text request
//!   goes out. Calls never block: they only change state and return actions.
//! - Three failures within a minute step down the accelerator (CUDA -> Vulkan -> processor); on the last one the engine
//!   stops with a reason for the diagnostics screen.
//! - A stop for failures is not for good: after a pause that grows from stop to stop (1, 5, 15, then
//!   every 60 min) the supervisor starts again from the top of the ladder; a long enough stretch of steady work resets
//!   the pause. A stop for another reason (a worker of another version, application exit) is not retried.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crate::protocol::{Alternative, ClientMsg, Outcome, PROTOCOL_VERSION, ReadyInfo, WorkerMsg};
use crate::select::Accelerator;

#[derive(Debug, Clone)]
pub struct Config {
    /// Accelerators to use, first = start, each next one = a step down. Normally a tail of CUDA, Vulkan, processor.
    pub ladder: Vec<Accelerator>,
    /// Longest time from launch to `ready` (model load and warm-up; Vulkan compiles shaders on its first run, up to
    /// 22 s on integrated graphics in the probe).
    pub start_timeout: Duration,
    /// Smallest hang threshold on a video card and on the processor.
    pub hang_gpu: Duration,
    pub hang_cpu: Duration,
    /// The threshold is at least this many times the longest uninterruptible computation measured at warm-up.
    pub hang_chunk_factor: u32,
    pub failure_window: Duration,
    pub failures_to_step_down: usize,
    /// Pauses before a new start after a stop for failures: the first stop waits the first one, each further stop in a
    /// row the next one, past the end the last one again.
    pub retry_pauses: Vec<Duration>,
    /// Ready this long without a failure: the next stop for failures waits the first pause again.
    pub steady_reset: Duration,
}

impl Config {
    /// Defaults: on a card 5 s (with 1 s, a card shared with another program gave false restarts
    /// in three runs of six, single portions of 1008 and 1025 ms; a false restart costs up to 50 s of Vulkan warm-up and
    /// counts towards a step down). On the processor 2 s: the worst suggestion took 0.4 s in a measurement. Three
    /// failures within a minute stop the worker.
    pub fn new(ladder: Vec<Accelerator>) -> Config {
        Config {
            ladder,
            start_timeout: Duration::from_secs(120),
            hang_gpu: Duration::from_secs(5),
            hang_cpu: Duration::from_secs(2),
            hang_chunk_factor: 3,
            failure_window: Duration::from_secs(60),
            failures_to_step_down: 3,
            retry_pauses: [1, 5, 15, 60].iter().map(|m| Duration::from_secs(m * 60)).collect(),
            steady_reset: Duration::from_secs(10 * 60),
        }
    }
}

/// What the engine is doing, for the diagnostics screen.
#[derive(Debug, Clone, PartialEq)]
pub enum EngineState {
    Starting { accelerator: Accelerator, generation: u64 },
    Ready { accelerator: Accelerator, generation: u64, pid: u32, info: ReadyInfo },
    Restarting { accelerator: Accelerator, generation: u64, reason: String },
    Stopped { reason: String },
}

impl EngineState {
    /// The state for the application log: which worker start it is and on what accelerator, the
    /// worker's process id and device once it is ready. The reasons are the supervisor's and the engine client's own
    /// messages, never the user's text.
    pub fn log_fields(&self) -> serde_json::Value {
        use serde_json::json;
        match self {
            EngineState::Starting { accelerator, generation } => json!({"engine": "starting", "accelerator": accelerator, "generation": generation}),
            EngineState::Ready { accelerator, generation, pid, info } => {
                json!({"engine": "ready", "accelerator": accelerator, "generation": generation, "pid": pid, "device": info.device})
            }
            EngineState::Restarting { accelerator, generation, reason } => {
                json!({"engine": "restarting", "accelerator": accelerator, "generation": generation, "reason": reason})
            }
            EngineState::Stopped { reason } => json!({"engine": "stopped", "reason": reason}),
        }
    }
}

/// A request of the application.
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Text { stable: String, typed: String, max_words: u32 },
    Alts { stable: String, typed: String, count: u32 },
    Rewrite { instruction: String, text: String, max_tokens: u32 },
    /// Scores of a typo's candidates.
    Score { stable: String, typed: String, words: Vec<String> },
}

impl Request {
    fn message(&self, id: u64) -> ClientMsg {
        match self.clone() {
            Request::Text { stable, typed, max_words } => ClientMsg::Text { id, stable, typed, max_words },
            Request::Alts { stable, typed, count } => ClientMsg::Alts { id, stable, typed, count },
            Request::Rewrite { instruction, text, max_tokens } => ClientMsg::Rewrite { id, instruction, text, max_tokens },
            Request::Score { stable, typed, words } => ClientMsg::Score { id, stable, typed, words },
        }
    }
}

/// Events for the application.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Word { id: u64, text: String },
    Token { id: u64, text: String },
    Alternatives { id: u64, words: Vec<Alternative> },
    Scores { id: u64, logprobs: Vec<f64> },
    Finished { id: u64, outcome: Outcome },
    State(EngineState),
}

/// What the caller must do.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Start a worker process for this generation on this accelerator.
    Launch { generation: u64, accelerator: Accelerator },
    /// Terminate the worker of this generation (it may already be gone).
    Kill { generation: u64 },
    Send { generation: u64, msg: ClientMsg },
    Emit(Event),
}

/// Counters for the diagnostics screen.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub state: EngineState,
    pub generation: u64,
    pub restarts: u64,
    /// Requests sent to the current worker since it became ready.
    pub sent_in_generation: u64,
    pub failures_in_window: usize,
    pub hang_threshold: Duration,
    /// Longest silence of the current worker with a request unfinished: the time from the previous message (or from
    /// sending the request) to the next message. The hang threshold must stay above it with a margin on every
    /// accelerator.
    pub longest_silence: Duration,
    /// When the current state began. While starting or restarting, `now - since` is how long the model has been
    /// loading and warming up (the first Vulkan warm-up took 9–22 s in measurements): the first-run window shows
    /// "preparing" with this time instead of an error.
    pub since: Instant,
    /// Starting or restarting and the worker has said hello: the process runs and is loading or warming up the model.
    pub loading: bool,
}

impl Status {
    /// Time in the current state.
    pub fn elapsed(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.since)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Starting,
    Ready,
    Restarting,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Alts,
    Rewrite,
    Score,
}

impl Request {
    fn kind(&self) -> Kind {
        match self {
            Request::Text { .. } => Kind::Text,
            Request::Alts { .. } => Kind::Alts,
            Request::Rewrite { .. } => Kind::Rewrite,
            Request::Score { .. } => Kind::Score,
        }
    }
}

pub struct Supervisor {
    cfg: Config,
    step: usize,
    generation: u64,
    phase: Phase,
    phase_since: Instant,
    state: EngineState,
    hello: bool,
    /// Process id from the worker's hello.
    pid: u32,
    restarts: u64,
    failures: Vec<Instant>,
    last_error: Option<String>,
    hang_threshold: Duration,
    /// Last message from the current worker, or the moment the first unfinished request was sent to it.
    last_heard: Instant,
    longest_silence: Duration,
    /// Sent to the current worker and not finished.
    in_flight: BTreeMap<u64, Request>,
    /// Cancellation remains authoritative until an acknowledgement or worker death.
    cancelled: BTreeSet<u64>,
    /// Waiting for `ready`: at most one of each kind, the newest.
    pending: BTreeMap<u64, Request>,
    /// Id of the newest text request; words and results of other texts are stale.
    latest_text: u64,
    sent_in_generation: u64,
    /// Stopped for failures: when the next start goes out. `None` while running and after a stop that is for good.
    retry_at: Option<Instant>,
    /// Stops for failures since the last steady stretch; picks the pause of the next one.
    retry_stops: usize,
}

impl Supervisor {
    /// A supervisor that has not launched anything yet; [`Supervisor::start`] launches the first worker.
    pub fn new(cfg: Config, now: Instant) -> Supervisor {
        assert!(!cfg.ladder.is_empty(), "the accelerator ladder needs at least one entry");
        let accelerator = cfg.ladder[0];
        let hang_threshold = if accelerator.is_gpu() { cfg.hang_gpu } else { cfg.hang_cpu };
        Supervisor {
            cfg,
            step: 0,
            generation: 0,
            phase: Phase::Starting,
            phase_since: now,
            state: EngineState::Starting { accelerator, generation: 0 },
            hello: false,
            pid: 0,
            restarts: 0,
            failures: Vec::new(),
            last_error: None,
            hang_threshold,
            last_heard: now,
            longest_silence: Duration::ZERO,
            in_flight: BTreeMap::new(),
            cancelled: BTreeSet::new(),
            pending: BTreeMap::new(),
            latest_text: 0,
            sent_in_generation: 0,
            retry_at: None,
            retry_stops: 0,
        }
    }

    pub fn accelerator(&self) -> Accelerator {
        self.cfg.ladder[self.step]
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn status(&self) -> Status {
        Status {
            state: self.state.clone(),
            generation: self.generation,
            restarts: self.restarts,
            sent_in_generation: self.sent_in_generation,
            failures_in_window: self.failures.len(),
            hang_threshold: self.hang_threshold,
            longest_silence: self.longest_silence,
            since: self.phase_since,
            loading: self.hello && matches!(self.phase, Phase::Starting | Phase::Restarting),
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.phase == Phase::Stopped
    }

    /// Stopped for failures: when the supervisor starts the engine again by itself.
    pub fn retry_at(&self) -> Option<Instant> {
        self.retry_at
    }

    /// Launches the first worker.
    pub fn start(&mut self, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        self.launch(now, Phase::Starting, None, &mut out);
        out
    }

    fn launch(&mut self, now: Instant, phase: Phase, reason: Option<String>, out: &mut Vec<Action>) {
        self.generation += 1;
        self.phase = phase;
        self.phase_since = now;
        self.hello = false;
        self.sent_in_generation = 0;
        self.longest_silence = Duration::ZERO;
        let accelerator = self.accelerator();
        self.hang_threshold = if accelerator.is_gpu() { self.cfg.hang_gpu } else { self.cfg.hang_cpu };
        out.push(Action::Launch { generation: self.generation, accelerator });
        let state = match reason {
            None => EngineState::Starting { accelerator, generation: self.generation },
            Some(reason) => EngineState::Restarting { accelerator, generation: self.generation, reason },
        };
        self.set_state(state, out);
    }

    fn set_state(&mut self, state: EngineState, out: &mut Vec<Action>) {
        self.state = state.clone();
        out.push(Action::Emit(Event::State(state)));
    }

    fn finish(id: u64, outcome: Outcome, out: &mut Vec<Action>) {
        out.push(Action::Emit(Event::Finished { id, outcome }));
    }

    /// A new request with an id that was never used before. Never blocks; returns what to do.
    pub fn request(&mut self, id: u64, req: Request, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        if let Phase::Stopped = self.phase {
            Self::finish(id, Outcome::Error(self.stop_reason()), &mut out);
            return out;
        }
        let kind = req.kind();
        if kind == Kind::Text {
            self.latest_text = id;
        }
        if self.phase == Phase::Ready {
            self.send(id, req, now, &mut out);
        } else {
            // keep only the newest request of each kind until the worker is ready
            let older: Vec<u64> = self.pending.iter().filter(|(_, r)| r.kind() == kind).map(|(i, _)| *i).collect();
            for old in older {
                self.pending.remove(&old);
                Self::finish(old, Outcome::Superseded, &mut out);
            }
            self.pending.insert(id, req);
        }
        out
    }

    /// Shortcut for a text update without a stable start and with the default word limit.
    pub fn text(&mut self, id: u64, typed: &str, now: Instant) -> Vec<Action> {
        self.request(id, Request::Text { stable: String::new(), typed: typed.to_string(), max_words: crate::text::MAX_WORDS as u32 }, now)
    }

    fn send(&mut self, id: u64, req: Request, now: Instant, out: &mut Vec<Action>) {
        if self.in_flight.is_empty() {
            self.last_heard = now;
        }
        out.push(Action::Send { generation: self.generation, msg: req.message(id) });
        self.in_flight.insert(id, req);
        self.sent_in_generation += 1;
    }

    /// Cancels a request: a pending one ends at once, a sent one is cancelled by the worker at its next boundary.
    /// Its local cancellation survives worker death and suppresses parts already in the pipe.
    pub fn cancel(&mut self, id: u64) -> Vec<Action> {
        let mut out = Vec::new();
        if self.pending.remove(&id).is_some() {
            Self::finish(id, Outcome::Cancelled, &mut out);
        } else if self.in_flight.contains_key(&id) && self.phase == Phase::Ready {
            self.cancelled.insert(id);
            out.push(Action::Send { generation: self.generation, msg: ClientMsg::Cancel { id } });
        }
        out
    }

    /// A message read from the worker of `generation`.
    pub fn worker_message(&mut self, generation: u64, msg: WorkerMsg, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        if generation != self.generation || self.phase == Phase::Stopped {
            return out;
        }
        if self.phase == Phase::Ready && !self.in_flight.is_empty() {
            self.longest_silence = self.longest_silence.max(now.saturating_duration_since(self.last_heard));
        }
        self.last_heard = now;
        if let Some((id, outcome)) = msg.terminal() {
            if let Some(req) = self.in_flight.remove(&id) {
                let outcome = if self.cancelled.remove(&id) {
                    Outcome::Cancelled
                } else {
                    match (req.kind(), outcome) {
                        (Kind::Text, Outcome::Done { .. }) if id != self.latest_text => Outcome::Superseded,
                        (_, o) => o,
                    }
                };
                Self::finish(id, outcome, &mut out);
            }
            return out;
        }
        match msg {
            WorkerMsg::Hello { version, pid } => {
                if version != PROTOCOL_VERSION {
                    let reason = format!(
                        "engine worker speaks protocol version {version}, this application expects version {PROTOCOL_VERSION}: \
                         the worker executable belongs to another version of WritePilot"
                    );
                    out.push(Action::Kill { generation: self.generation });
                    self.stop(reason, now, &mut out);
                } else {
                    self.hello = true;
                    self.pid = pid;
                }
            }
            WorkerMsg::Ready(info) => {
                if !self.hello {
                    out.push(Action::Kill { generation: self.generation });
                    self.stop("engine worker reported ready without a protocol hello: it is not a WritePilot engine of this version".into(), now, &mut out);
                    return out;
                }
                if matches!(self.phase, Phase::Starting | Phase::Restarting) {
                    self.phase = Phase::Ready;
                    self.phase_since = now;
                    let base = if self.accelerator().is_gpu() { self.cfg.hang_gpu } else { self.cfg.hang_cpu };
                    let chunk = Duration::from_secs_f64((info.max_chunk_ms.max(0.0) / 1000.0) * f64::from(self.cfg.hang_chunk_factor));
                    self.hang_threshold = base.max(chunk);
                    let state = EngineState::Ready { accelerator: self.accelerator(), generation: self.generation, pid: self.pid, info };
                    self.set_state(state, &mut out);
                    let pending = std::mem::take(&mut self.pending);
                    for (id, req) in pending {
                        self.send(id, req, now, &mut out);
                    }
                }
            }
            WorkerMsg::Word { id, text } => {
                if id == self.latest_text && self.in_flight.contains_key(&id) && !self.cancelled.contains(&id) {
                    out.push(Action::Emit(Event::Word { id, text }));
                }
            }
            WorkerMsg::Token { id, text } => {
                if self.in_flight.contains_key(&id) && !self.cancelled.contains(&id) {
                    out.push(Action::Emit(Event::Token { id, text }));
                }
            }
            WorkerMsg::Alts { id, words } => {
                if self.in_flight.contains_key(&id) && !self.cancelled.contains(&id) {
                    out.push(Action::Emit(Event::Alternatives { id, words }));
                }
            }
            WorkerMsg::Scores { id, logprobs } => {
                if self.in_flight.contains_key(&id) && !self.cancelled.contains(&id) {
                    out.push(Action::Emit(Event::Scores { id, logprobs }));
                }
            }
            WorkerMsg::Error { id: None, message } => self.last_error = Some(message),
            WorkerMsg::Alive { .. } | WorkerMsg::Done { .. } | WorkerMsg::Superseded { .. } | WorkerMsg::Cancelled { .. } | WorkerMsg::Error { .. } => {}
        }
        out
    }

    /// The worker of `generation` is gone: end of data in its channel, its process ended, or the channel failed.
    pub fn worker_gone(&mut self, generation: u64, what: &str, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        if generation == self.generation && self.phase != Phase::Stopped {
            self.fail(format!("engine worker {what}"), now, &mut out);
        }
        out
    }

    /// The client did not start the worker of `generation` because its device cannot hold the model right now (not
    /// enough free video memory by the system-wide count): this step of the ladder is skipped at
    /// once with the reason, instead of three blind load attempts.
    pub fn launch_refused(&mut self, generation: u64, reason: &str, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        if generation != self.generation || self.phase == Phase::Stopped {
            return out;
        }
        let from = self.accelerator();
        if self.step + 1 >= self.cfg.ladder.len() {
            self.stop_for_failures(format!("{reason}; {from:?} skipped, no slower accelerator left"), now, &mut out);
            return out;
        }
        self.step += 1;
        self.failures.clear();
        let reason = format!("{reason}; {from:?} skipped, switching to {:?}", self.accelerator());
        self.requeue(&reason, &mut out);
        self.restarts += 1;
        self.launch(now, Phase::Restarting, Some(reason), &mut out);
        out
    }

    /// The worker could not be started at all (missing executable, no handles).
    pub fn launch_failed(&mut self, generation: u64, error: &str, now: Instant) -> Vec<Action> {
        self.worker_gone(generation, &format!("could not be started: {error}"), now)
    }

    /// Periodic check: start timeout and hang.
    pub fn tick(&mut self, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        match self.phase {
            Phase::Starting | Phase::Restarting => {
                if now.saturating_duration_since(self.phase_since) > self.cfg.start_timeout {
                    let reason = format!("engine worker not ready within {} s", self.cfg.start_timeout.as_secs());
                    self.fail(reason, now, &mut out);
                }
            }
            Phase::Ready => {
                if self.retry_stops > 0 && now.saturating_duration_since(self.phase_since) >= self.cfg.steady_reset {
                    self.retry_stops = 0;
                }
                let silent = now.saturating_duration_since(self.last_heard);
                if !self.in_flight.is_empty() && silent > self.hang_threshold {
                    let reason = format!("engine worker hung: no message for {} ms with a request unfinished", silent.as_millis());
                    self.fail(reason, now, &mut out);
                }
            }
            Phase::Stopped => {
                if self.retry_at.is_some_and(|at| now >= at) {
                    self.retry_at = None;
                    // the whole ladder again, as a new start of the program would do: the processor is the step that
                    // just failed, and what drove the cards down (memory taken by another program, a driver reset)
                    // may be over
                    self.step = 0;
                    self.failures.clear();
                    self.last_error = None;
                    let reason = format!("new start attempt {} after a stop for failures", self.retry_stops);
                    self.restarts += 1;
                    self.launch(now, Phase::Restarting, Some(reason), &mut out);
                }
            }
        }
        out
    }

    /// Stops the engine for good (application exit).
    pub fn shutdown(&mut self, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        if self.phase != Phase::Stopped {
            out.push(Action::Kill { generation: self.generation });
            self.stop("engine shut down".into(), now, &mut out);
        } else if self.retry_at.is_some() {
            self.stop("engine shut down".into(), now, &mut out);
        }
        out
    }

    fn stop_reason(&self) -> String {
        match &self.state {
            EngineState::Stopped { reason } => reason.clone(),
            _ => "engine stopped".into(),
        }
    }

    /// A stop that the supervisor retries by itself after a pause.
    fn stop_for_failures(&mut self, reason: String, now: Instant, out: &mut Vec<Action>) {
        let pauses = &self.cfg.retry_pauses;
        let Some(pause) = pauses.get(self.retry_stops.min(pauses.len().saturating_sub(1))).copied() else {
            self.stop(reason, now, out);
            return;
        };
        self.retry_stops += 1;
        let reason = format!("{reason}; next start attempt in {} min", pause.as_secs().div_ceil(60));
        self.stop(reason, now, out);
        self.retry_at = Some(now + pause);
    }

    fn stop(&mut self, reason: String, now: Instant, out: &mut Vec<Action>) {
        self.retry_at = None;
        self.phase = Phase::Stopped;
        self.phase_since = now;
        for (id, _) in std::mem::take(&mut self.in_flight).into_iter().chain(std::mem::take(&mut self.pending)) {
            let outcome = if self.cancelled.remove(&id) { Outcome::Cancelled } else { Outcome::Error(reason.clone()) };
            Self::finish(id, outcome, out);
        }
        self.set_state(EngineState::Stopped { reason }, out);
    }

    fn fail(&mut self, what: String, now: Instant, out: &mut Vec<Action>) {
        let reason = match self.last_error.take() {
            Some(e) => format!("{what} (worker reported: {e})"),
            None => what,
        };
        out.push(Action::Kill { generation: self.generation });
        self.failures.push(now);
        let window = self.cfg.failure_window;
        self.failures.retain(|t| now.saturating_duration_since(*t) < window);
        let mut reason = reason;
        if self.failures.len() >= self.cfg.failures_to_step_down {
            let from = self.accelerator();
            if self.step + 1 < self.cfg.ladder.len() {
                self.step += 1;
                self.failures.clear();
                reason = format!("{reason}; {} failures within {} s on {from:?}, switching to {:?}", self.cfg.failures_to_step_down, window.as_secs(), self.accelerator());
            } else {
                let reason = format!("{reason}; {} failures within {} s on {from:?}, no slower accelerator left", self.cfg.failures_to_step_down, window.as_secs());
                self.stop_for_failures(reason, now, out);
                return;
            }
        }
        self.requeue(&reason, out);
        self.restarts += 1;
        self.launch(now, Phase::Restarting, Some(reason), out);
    }

    /// Requests of a dead worker: the newest text and alternatives go again after `ready`, a Rewrite that already
    /// streamed tokens cannot be continued and ends with an error.
    fn requeue(&mut self, reason: &str, out: &mut Vec<Action>) {
        for (id, req) in std::mem::take(&mut self.in_flight) {
            if self.cancelled.remove(&id) {
                Self::finish(id, Outcome::Cancelled, out);
                continue;
            }
            match req.kind() {
                Kind::Text if id == self.latest_text && !self.pending.values().any(|r| r.kind() == Kind::Text) => {
                    self.pending.insert(id, req);
                }
                Kind::Text => Self::finish(id, Outcome::Superseded, out),
                Kind::Alts if !self.pending.values().any(|r| r.kind() == Kind::Alts) => {
                    self.pending.insert(id, req);
                }
                Kind::Alts => Self::finish(id, Outcome::Superseded, out),
                // a score is worth only right away: the typo waits for it at most a moment and then takes the
                // dictionary's fix
                Kind::Score => Self::finish(id, Outcome::Superseded, out),
                Kind::Rewrite => Self::finish(id, Outcome::Error(format!("Rewrite stopped: {reason}")), out),
            }
        }
    }
}

/// Compute failures in a row after which the worker gives up: a device that
/// fails every `llama_decode` would otherwise stay "ready" and end every request with an error, without a restart or
/// a step down.
pub const COMPUTE_FAILURES_TO_EXIT: u32 = 3;

/// Counts compute failures of the worker in a row. Errors of the request itself (a text too long for the context, a
/// wrong number of alternatives) neither count nor reset the run; a request that computed resets it.
#[derive(Debug, Default, Clone)]
pub struct ComputeFailures {
    run: u32,
}

impl ComputeFailures {
    /// A failure of the device rather than of the request: llama.cpp could not compute a batch.
    pub fn is_compute_error(message: &str) -> bool {
        message.contains("llama_decode returned")
    }

    /// Records the end of one request (`Err` with its message). `Some(reason)` when the worker must exit: the
    /// reason goes to the client as an error without a request id and becomes part of the failure reason.
    pub fn record(&mut self, result: Result<(), &str>) -> Option<String> {
        match result {
            Ok(()) => self.run = 0,
            Err(m) if Self::is_compute_error(m) => {
                self.run += 1;
                if self.run >= COMPUTE_FAILURES_TO_EXIT {
                    return Some(format!("{} compute errors in a row, the last: {m}", self.run));
                }
            }
            Err(_) => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GPU_LADDER: [Accelerator; 3] = [Accelerator::Cuda, Accelerator::Vulkan, Accelerator::Cpu];

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn ready_info(gpu: bool, max_chunk_ms: f64) -> ReadyInfo {
        ReadyInfo {
            device: if gpu { "CUDA0".into() } else { "cpu".into() },
            gpu,
            model_load_ms: 1000.0,
            warmup_ms: 200.0,
            prompt_tokens_per_s: 1000.0,
            max_chunk_ms,
            portion_tokens: if gpu { 128 } else { 32 },
            n_ctx: 4096,
        }
    }

    /// The supervisor with a fake clock and a record of every action.
    struct Rig {
        s: Supervisor,
        t0: Instant,
        now: Instant,
        actions: Vec<Action>,
    }

    impl Rig {
        fn new(ladder: &[Accelerator]) -> Rig {
            let t0 = Instant::now();
            let mut s = Supervisor::new(Config::new(ladder.to_vec()), t0);
            let actions = s.start(t0);
            Rig { s, t0, now: t0, actions }
        }

        fn ready(ladder: &[Accelerator]) -> Rig {
            let mut r = Rig::new(ladder);
            r.make_ready(10.0);
            r
        }

        fn advance(&mut self, d: Duration) {
            self.now += d;
            let a = self.s.tick(self.now);
            self.actions.extend(a);
        }

        fn at(&mut self, d: Duration) {
            assert!(self.t0 + d >= self.now);
            let delta = self.t0 + d - self.now;
            self.advance(delta);
        }

        fn make_ready(&mut self, max_chunk_ms: f64) {
            let g = self.s.generation();
            let gpu = self.s.accelerator().is_gpu();
            self.msg(g, WorkerMsg::Hello { version: PROTOCOL_VERSION, pid: 100 + g as u32 });
            self.msg(g, WorkerMsg::Ready(ready_info(gpu, max_chunk_ms)));
        }

        fn msg(&mut self, generation: u64, m: WorkerMsg) {
            let a = self.s.worker_message(generation, m, self.now);
            self.actions.extend(a);
        }

        fn text(&mut self, id: u64, typed: &str) {
            let a = self.s.text(id, typed, self.now);
            self.actions.extend(a);
        }

        fn req(&mut self, id: u64, r: Request) {
            let a = self.s.request(id, r, self.now);
            self.actions.extend(a);
        }

        fn gone(&mut self, generation: u64) {
            let a = self.s.worker_gone(generation, "exited", self.now);
            self.actions.extend(a);
        }

        fn take(&mut self) -> Vec<Action> {
            std::mem::take(&mut self.actions)
        }

        fn launches(&self) -> Vec<(u64, Accelerator)> {
            self.actions
                .iter()
                .filter_map(|a| match a {
                    Action::Launch { generation, accelerator } => Some((*generation, *accelerator)),
                    _ => None,
                })
                .collect()
        }

        fn sent(&self) -> Vec<(u64, ClientMsg)> {
            self.actions
                .iter()
                .filter_map(|a| match a {
                    Action::Send { generation, msg } => Some((*generation, msg.clone())),
                    _ => None,
                })
                .collect()
        }

        fn events(&self) -> Vec<Event> {
            self.actions
                .iter()
                .filter_map(|a| match a {
                    Action::Emit(e) => Some(e.clone()),
                    _ => None,
                })
                .collect()
        }

        fn finished(&self) -> Vec<(u64, Outcome)> {
            self.events()
                .into_iter()
                .filter_map(|e| match e {
                    Event::Finished { id, outcome } => Some((id, outcome)),
                    _ => None,
                })
                .collect()
        }

        fn kills(&self) -> Vec<u64> {
            self.actions
                .iter()
                .filter_map(|a| match a {
                    Action::Kill { generation } => Some(*generation),
                    _ => None,
                })
                .collect()
        }
    }

    fn text_msg(id: u64, typed: &str) -> ClientMsg {
        ClientMsg::Text { id, stable: String::new(), typed: typed.into(), max_words: crate::text::MAX_WORDS as u32 }
    }

    #[test]
    fn start_launches_on_the_first_accelerator_and_becomes_ready() {
        let mut r = Rig::new(&GPU_LADDER);
        assert_eq!(r.launches(), vec![(1, Accelerator::Cuda)]);
        assert!(matches!(r.s.status().state, EngineState::Starting { accelerator: Accelerator::Cuda, generation: 1 }));
        r.take();
        r.make_ready(10.0);
        match r.s.status().state {
            EngineState::Ready { accelerator, generation, pid, .. } => {
                assert_eq!((accelerator, generation, pid), (Accelerator::Cuda, 1, 101));
            }
            s => panic!("{s:?}"),
        }
        assert!(matches!(r.events().as_slice(), [Event::State(EngineState::Ready { .. })]));
    }

    #[test]
    fn texts_during_start_keep_only_the_newest_and_one_request_goes_out() {
        let mut r = Rig::new(&GPU_LADDER);
        for i in 1..=10 {
            r.text(i, &format!("text {i}"));
        }
        assert!(r.sent().is_empty(), "nothing is sent before ready");
        let superseded: Vec<u64> = r.finished().into_iter().filter(|(_, o)| *o == Outcome::Superseded).map(|(i, _)| i).collect();
        assert_eq!(superseded, (1..=9).collect::<Vec<_>>());
        r.take();
        r.make_ready(10.0);
        assert_eq!(r.sent(), vec![(1, text_msg(10, "text 10"))]);
        assert_eq!(r.s.status().sent_in_generation, 1);
    }

    #[test]
    fn words_and_done_of_a_stale_text_are_dropped() {
        let mut r = Rig::ready(&GPU_LADDER);
        r.text(1, "Hello wor");
        r.text(2, "Hello worl");
        r.take();
        r.msg(1, WorkerMsg::Word { id: 1, text: "ld is".into() });
        assert!(r.events().is_empty(), "a word of the stale text must not reach the application");
        r.msg(1, WorkerMsg::Done { id: 1, text: "ld is big".into() });
        assert_eq!(r.finished(), vec![(1, Outcome::Superseded)], "a finished stale suggestion is not shown");
        r.take();
        r.msg(1, WorkerMsg::Word { id: 2, text: "d is".into() });
        r.msg(1, WorkerMsg::Done { id: 2, text: "d is big".into() });
        assert_eq!(
            r.events(),
            vec![Event::Word { id: 2, text: "d is".into() }, Event::Finished { id: 2, outcome: Outcome::Done { text: "d is big".into() } }]
        );
    }

    #[test]
    fn messages_of_an_earlier_launch_are_dropped() {
        let mut r = Rig::ready(&GPU_LADDER);
        r.text(1, "abc");
        r.gone(1);
        assert_eq!(r.launches(), vec![(1, Accelerator::Cuda), (2, Accelerator::Cuda)]);
        r.take();
        r.msg(1, WorkerMsg::Word { id: 1, text: "old".into() });
        r.msg(1, WorkerMsg::Done { id: 1, text: "old".into() });
        r.gone(1); // the second report of the same death (process handle after end of pipe)
        assert!(r.actions.is_empty(), "{:?}", r.actions);
        r.make_ready(10.0);
        assert_eq!(r.sent(), vec![(2, text_msg(1, "abc"))], "the unfinished newest text goes again, once");
        r.take();
        r.msg(2, WorkerMsg::Done { id: 1, text: "def".into() });
        assert_eq!(r.finished(), vec![(1, Outcome::Done { text: "def".into() })]);
    }

    #[test]
    fn hang_is_silence_with_a_request_unfinished() {
        let mut r = Rig::ready(&GPU_LADDER);
        let threshold = r.s.status().hang_threshold;
        assert_eq!(threshold, ms(5000), "GPU default; the warm-up chunk of 10 ms does not raise it");
        r.advance(ms(20_000));
        assert!(r.kills().is_empty(), "idle worker without requests is not hung");
        r.text(1, "abc");
        // The silences that gave false restarts with 1 s (a card shared with another program) are not hangs now.
        r.advance(ms(1025));
        r.msg(1, WorkerMsg::Alive { id: 1 });
        r.advance(ms(4999));
        r.msg(1, WorkerMsg::Alive { id: 1 });
        assert!(r.kills().is_empty(), "1025 ms and 4999 ms of silence on a card are not hangs");
        r.advance(threshold);
        assert!(r.kills().is_empty(), "exactly at the threshold is not yet a hang");
        r.advance(ms(1));
        assert_eq!(r.kills(), vec![1]);
        assert_eq!(r.launches().last(), Some(&(2, Accelerator::Cuda)));
        assert!(matches!(r.s.status().state, EngineState::Restarting { generation: 2, ref reason, .. } if reason.contains("hung")));
    }

    #[test]
    fn messages_keep_a_long_request_alive() {
        let mut r = Rig::ready(&GPU_LADDER);
        r.req(1, Request::Rewrite { instruction: "fix".into(), text: "t".into(), max_tokens: 500 });
        for _ in 0..40 {
            r.advance(ms(500));
            r.msg(1, WorkerMsg::Alive { id: 1 });
        }
        assert!(r.kills().is_empty(), "20 s of portions with alive messages is not a hang");
        r.msg(1, WorkerMsg::Done { id: 1, text: "fixed".into() });
        r.advance(ms(10_000));
        assert!(r.kills().is_empty());
    }

    #[test]
    fn longest_silence_counts_only_gaps_with_a_request_unfinished() {
        let mut r = Rig::ready(&GPU_LADDER);
        r.advance(ms(5000));
        r.msg(1, WorkerMsg::Alive { id: 99 });
        assert_eq!(r.s.status().longest_silence, ms(0), "an idle gap is not a silence");
        r.req(1, Request::Rewrite { instruction: "fix".into(), text: "t".into(), max_tokens: 500 });
        r.advance(ms(300));
        r.msg(1, WorkerMsg::Alive { id: 1 });
        r.advance(ms(700));
        r.msg(1, WorkerMsg::Token { id: 1, text: "x".into() });
        r.advance(ms(200));
        r.msg(1, WorkerMsg::Done { id: 1, text: "x".into() });
        assert_eq!(r.s.status().longest_silence, ms(700));
        r.advance(ms(900));
        r.text(2, "abc");
        r.advance(ms(400));
        r.msg(1, WorkerMsg::Done { id: 2, text: "def".into() });
        assert_eq!(r.s.status().longest_silence, ms(700), "the gap is counted from sending, not from the idle time before");
        r.text(3, "abcd");
        r.advance(ms(950));
        r.msg(1, WorkerMsg::Done { id: 3, text: "ef".into() });
        assert_eq!(r.s.status().longest_silence, ms(950));
        r.gone(1);
        let g = r.s.generation();
        r.make_ready(10.0);
        assert_eq!((g, r.s.status().longest_silence), (2, ms(0)), "a new worker starts from zero");
    }

    #[test]
    fn hang_threshold_grows_with_the_measured_chunk() {
        let mut r = Rig::new(&[Accelerator::Cpu]);
        r.make_ready(1700.0); // 512 tokens on a slow processor
        assert_eq!(r.s.status().hang_threshold, ms(5100));
        let mut r = Rig::new(&[Accelerator::Cpu]);
        r.make_ready(100.0);
        assert_eq!(r.s.status().hang_threshold, ms(2000), "processor default");
    }

    #[test]
    fn hundred_fast_text_changes_cause_no_restart() {
        let mut r = Rig::ready(&GPU_LADDER);
        let mut id = 0;
        // 100 updates 20 ms apart: 2 s in total, twice the hang threshold; the worker supersedes each older text
        for i in 0..100 {
            id += 1;
            r.text(id, &format!("typed {i}"));
            r.advance(ms(15));
            if id > 1 {
                r.msg(1, WorkerMsg::Superseded { id: id - 1 });
            }
            r.advance(ms(5));
        }
        r.msg(1, WorkerMsg::Word { id, text: "word".into() });
        r.msg(1, WorkerMsg::Done { id, text: "word".into() });
        assert!(r.kills().is_empty(), "{:?}", r.kills());
        assert_eq!(r.s.status().restarts, 0);
        let fin = r.finished();
        assert_eq!(fin.len(), 100, "each request has exactly one ending");
        assert!(fin[..99].iter().all(|(_, o)| *o == Outcome::Superseded));
        assert_eq!(fin[99], (100, Outcome::Done { text: "word".into() }));
    }

    #[test]
    fn oldest_request_age_is_not_a_hang() {
        let mut r = Rig::ready(&GPU_LADDER);
        // a text request is queued behind a long Rewrite; the worker keeps talking, the text stays unfinished for 3 s
        r.req(1, Request::Rewrite { instruction: "fix".into(), text: "t".into(), max_tokens: 500 });
        r.text(2, "abc");
        for _ in 0..30 {
            r.advance(ms(100));
            r.msg(1, WorkerMsg::Token { id: 1, text: "x".into() });
        }
        assert!(r.kills().is_empty());
    }

    #[test]
    fn restart_resends_newest_text_and_ends_a_running_rewrite() {
        let mut r = Rig::ready(&GPU_LADDER);
        r.req(1, Request::Rewrite { instruction: "fix".into(), text: "t".into(), max_tokens: 50 });
        r.text(2, "first");
        r.text(3, "second");
        r.req(4, Request::Alts { stable: "About the writer: врач\n".into(), typed: "Добрый день,".into(), count: 5 });
        r.take();
        r.gone(1);
        let fin = r.finished();
        assert_eq!(fin.len(), 2, "{fin:?}");
        assert!(matches!(&fin[0], (1, Outcome::Error(e)) if e.contains("Rewrite stopped")));
        assert_eq!(fin[1], (2, Outcome::Superseded));
        r.take();
        // more typing while the worker restarts
        r.text(5, "second word");
        assert_eq!(r.finished(), vec![(3, Outcome::Superseded)]);
        r.take();
        r.make_ready(10.0);
        assert_eq!(r.sent(), vec![(2, ClientMsg::Alts { id: 4, stable: "About the writer: врач\n".into(), typed: "Добрый день,".into(), count: 5 }), (2, text_msg(5, "second word"))]);
    }

    #[test]
    fn three_failures_within_a_minute_step_down_the_accelerator() {
        let mut r = Rig::ready(&GPU_LADDER);
        // two failures, then a pause longer than the window: no step down
        r.gone(1);
        r.at(ms(10_000));
        r.gone(2);
        r.at(ms(80_000));
        r.gone(3);
        assert_eq!(r.s.accelerator(), Accelerator::Cuda, "failures older than a minute do not count");
        r.at(ms(81_000));
        r.gone(4);
        assert_eq!(r.s.accelerator(), Accelerator::Cuda);
        r.at(ms(82_000));
        r.gone(5);
        assert_eq!(r.s.accelerator(), Accelerator::Vulkan, "third failure within 60 s");
        assert!(matches!(r.s.status().state, EngineState::Restarting { accelerator: Accelerator::Vulkan, ref reason, .. } if reason.contains("switching to Vulkan")));
        for (i, g) in (6..=8).enumerate() {
            r.at(ms(83_000 + i as u64 * 1000));
            r.gone(g);
        }
        assert_eq!(r.s.accelerator(), Accelerator::Cpu);
        assert_eq!(r.launches().last(), Some(&(9, Accelerator::Cpu)));
        r.text(77, "pending while starting");
        for (i, g) in (9..=11).enumerate() {
            r.at(ms(90_000 + i as u64 * 1000));
            r.gone(g);
        }
        match r.s.status().state {
            EngineState::Stopped { reason } => assert!(reason.contains("no slower accelerator"), "{reason}"),
            s => panic!("{s:?}"),
        }
        assert_eq!(r.launches().last(), Some(&(11, Accelerator::Cpu)), "no launch after the stop");
        assert!(r.finished().iter().any(|(id, o)| *id == 77 && matches!(o, Outcome::Error(_))), "the pending text ends with the stop");
        r.take();
        r.text(78, "after stop");
        assert!(matches!(r.finished().as_slice(), [(78, Outcome::Error(e))] if e.contains("no slower accelerator")));
        assert!(r.sent().is_empty());
    }

    #[test]
    fn warm_up_is_its_own_state_with_its_time() {
        let mut r = Rig::new(&GPU_LADDER);
        let st = r.s.status();
        assert!(matches!(st.state, EngineState::Starting { generation: 1, .. }), "{:?}", st.state);
        assert_eq!((st.since, st.loading), (r.t0, false));
        r.at(ms(800));
        r.msg(1, WorkerMsg::Hello { version: PROTOCOL_VERSION, pid: 7 });
        // A first Vulkan warm-up of 22 s (integrated graphics, measured) is still "preparing", not a failure.
        r.at(ms(22_800));
        let st = r.s.status();
        assert!(matches!(st.state, EngineState::Starting { .. }), "{:?}", st.state);
        assert!(st.loading);
        assert_eq!(st.elapsed(r.now), ms(22_800));
        assert!(r.kills().is_empty());
        assert!(Config::new(GPU_LADDER.to_vec()).start_timeout >= ms(22_000) * 4, "the start timeout covers a long first warm-up");
        r.msg(1, WorkerMsg::Ready(ready_info(true, 10.0)));
        let st = r.s.status();
        assert!(matches!(st.state, EngineState::Ready { .. }));
        assert_eq!((st.since, st.loading), (r.now, false));
    }

    #[test]
    fn start_timeout_counts_as_a_failure() {
        let mut r = Rig::new(&GPU_LADDER);
        r.advance(ms(120_000));
        assert!(r.kills().is_empty());
        r.advance(ms(1));
        assert_eq!(r.kills(), vec![1]);
        assert!(matches!(r.s.status().state, EngineState::Restarting { generation: 2, ref reason, .. } if reason.contains("not ready")));
    }

    #[test]
    fn protocol_version_mismatch_stops_with_a_reason() {
        let mut r = Rig::new(&GPU_LADDER);
        r.text(1, "abc");
        r.take();
        r.msg(1, WorkerMsg::Hello { version: PROTOCOL_VERSION + 1, pid: 5 });
        assert_eq!(r.kills(), vec![1]);
        assert!(r.launches().is_empty(), "a mismatching worker is not restarted");
        match r.s.status().state {
            EngineState::Stopped { reason } => {
                assert!(reason.contains(&format!("version {}", PROTOCOL_VERSION + 1)), "{reason}");
                assert!(reason.contains(&format!("expects version {PROTOCOL_VERSION}")), "{reason}");
            }
            s => panic!("{s:?}"),
        }
        assert!(matches!(r.finished().as_slice(), [(1, Outcome::Error(_))]));
    }

    #[test]
    fn ready_without_hello_is_refused() {
        let mut r = Rig::new(&GPU_LADDER);
        r.msg(1, WorkerMsg::Ready(ready_info(true, 10.0)));
        assert!(matches!(r.s.status().state, EngineState::Stopped { .. }));
    }

    #[test]
    fn worker_error_without_request_is_part_of_the_failure_reason() {
        let mut r = Rig::new(&GPU_LADDER);
        r.msg(1, WorkerMsg::Hello { version: PROTOCOL_VERSION, pid: 1 });
        r.msg(1, WorkerMsg::Error { id: None, message: "model file not found".into() });
        r.gone(1);
        assert!(matches!(r.s.status().state, EngineState::Restarting { ref reason, .. } if reason.contains("model file not found")));
    }

    #[test]
    fn cancel_pending_and_sent_requests() {
        let mut r = Rig::new(&GPU_LADDER);
        r.req(1, Request::Rewrite { instruction: "fix".into(), text: "t".into(), max_tokens: 5 });
        let a = r.s.cancel(1);
        assert_eq!(a, vec![Action::Emit(Event::Finished { id: 1, outcome: Outcome::Cancelled })]);
        r.make_ready(10.0);
        r.take();
        r.req(2, Request::Rewrite { instruction: "fix".into(), text: "t".into(), max_tokens: 5 });
        r.take();
        assert_eq!(r.s.cancel(2), vec![Action::Send { generation: 1, msg: ClientMsg::Cancel { id: 2 } }]);
        assert!(r.s.cancel(99).is_empty(), "unknown id");
        r.msg(1, WorkerMsg::Token { id: 2, text: "a".into() });
        r.msg(1, WorkerMsg::Cancelled { id: 2 });
        r.msg(1, WorkerMsg::Token { id: 2, text: "late".into() });
        assert_eq!(r.events(), vec![Event::Finished { id: 2, outcome: Outcome::Cancelled }]);
    }

    #[test]
    fn cancelled_text_is_not_requeued_when_the_worker_dies_before_acknowledging() {
        let mut r = Rig::ready(&GPU_LADDER);
        r.req(1, Request::Text { stable: "synthetic deleted profile".into(), typed: "An unfinished thought".into(), max_words: 12 });
        r.take();
        r.s.cancel(1);
        r.gone(1);
        r.make_ready(10.0);
        assert!(r.sent().is_empty(), "a cancelled prompt must not reach the replacement worker");
        assert_eq!(r.finished(), [(1, Outcome::Cancelled)]);
        r.msg(1, WorkerMsg::Done { id: 1, text: "old result".into() });
        r.msg(2, WorkerMsg::Cancelled { id: 1 });
        assert_eq!(r.finished(), [(1, Outcome::Cancelled)], "late acknowledgements cannot finish twice");
    }

    #[test]
    fn cancelled_alternatives_are_not_requeued_but_the_uncancelled_text_survives() {
        let mut r = Rig::ready(&GPU_LADDER);
        r.req(1, Request::Alts { stable: "synthetic deleted profile".into(), typed: "A prefix ".into(), count: 5 });
        r.text(2, "New writing");
        r.take();
        r.s.cancel(1);
        r.gone(1);
        r.make_ready(10.0);
        assert_eq!(r.sent(), [(2, text_msg(2, "New writing"))], "only the live request may be retried");
        assert_eq!(r.finished(), [(1, Outcome::Cancelled)]);
        r.msg(2, WorkerMsg::Done { id: 2, text: " continues".into() });
        assert_eq!(r.finished(), [(1, Outcome::Cancelled), (2, Outcome::Done { text: " continues".into() })]);
    }

    #[test]
    fn scores_reach_the_worker_and_come_back_and_are_not_retried_by_a_new_worker() {
        let mut r = Rig::ready(&GPU_LADDER);
        let words = vec!["automaticly".to_string(), "automatically".to_string()];
        r.req(1, Request::Score { stable: "s".into(), typed: "It saves ".into(), words: words.clone() });
        assert_eq!(r.sent(), [(1, ClientMsg::Score { id: 1, stable: "s".into(), typed: "It saves ".into(), words: words.clone() })]);
        r.msg(1, WorkerMsg::Scores { id: 1, logprobs: vec![-20.0, -8.0] });
        r.msg(1, WorkerMsg::Done { id: 1, text: String::new() });
        let ev: Vec<Event> = r.events().into_iter().filter(|e| !matches!(e, Event::State(_))).collect();
        assert_eq!(ev, [Event::Scores { id: 1, logprobs: vec![-20.0, -8.0] }, Event::Finished { id: 1, outcome: Outcome::Done { text: String::new() } }]);
        // a score asked of a worker that died is worth nothing later: it ends instead of going again
        r.req(2, Request::Score { stable: "s".into(), typed: "It saves ".into(), words });
        r.take();
        r.gone(1);
        r.make_ready(10.0);
        assert!(r.sent().is_empty());
        assert_eq!(r.finished(), [(2, Outcome::Superseded)]);
    }

    #[test]
    fn cancelled_requests_drop_late_parts_and_report_cancelled_even_when_done_arrives_first() {
        let mut r = Rig::ready(&GPU_LADDER);
        r.text(1, "An unfinished thought");
        r.take();
        r.s.cancel(1);
        r.msg(1, WorkerMsg::Word { id: 1, text: " continues".into() });
        r.msg(1, WorkerMsg::Token { id: 1, text: "ignored".into() });
        r.msg(1, WorkerMsg::Alts { id: 1, words: vec![Alternative { word: "ignored".into(), probability: 1.0 }] });
        r.msg(1, WorkerMsg::Done { id: 1, text: " continues".into() });
        r.msg(1, WorkerMsg::Cancelled { id: 1 });
        assert_eq!(r.events(), [Event::Finished { id: 1, outcome: Outcome::Cancelled }]);
        assert!(r.s.cancel(1).is_empty());
        r.gone(1);
        r.make_ready(10.0);
        assert!(r.sent().is_empty());
        assert_eq!(r.finished(), [(1, Outcome::Cancelled)]);
    }

    #[test]
    fn shutdown_kills_and_ends_everything() {
        let mut r = Rig::ready(&GPU_LADDER);
        r.text(1, "a");
        r.take();
        let a = r.s.shutdown(r.now);
        assert_eq!(a[0], Action::Kill { generation: 1 });
        assert!(a.contains(&Action::Emit(Event::Finished { id: 1, outcome: Outcome::Error("engine shut down".into()) })));
        assert!(r.s.is_stopped());
        assert!(r.s.shutdown(r.now).is_empty());
    }

    /// A long mixed sequence with faults: every request id gets exactly one ending, no matter what happens.
    #[test]
    fn every_request_ends_exactly_once_under_faults() {
        let mut r = Rig::ready(&[Accelerator::Cuda, Accelerator::Cpu]);
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut rnd = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let mut next_id = 0;
        for _ in 0..3000 {
            if r.s.is_stopped() {
                break;
            }
            let g = r.s.generation();
            let in_flight: Vec<u64> = r.s.in_flight.keys().copied().collect();
            match rnd(12) {
                0..=3 => {
                    next_id += 1;
                    r.text(next_id, "t");
                }
                4 => {
                    next_id += 1;
                    r.req(next_id, Request::Rewrite { instruction: "i".into(), text: "t".into(), max_tokens: 9 });
                }
                5 => {
                    next_id += 1;
                    r.req(next_id, Request::Alts { stable: String::new(), typed: "t ".into(), count: 3 });
                }
                6 if !in_flight.is_empty() => {
                    let id = in_flight[rnd(in_flight.len() as u64) as usize];
                    r.msg(g, if rnd(2) == 0 { WorkerMsg::Done { id, text: "x".into() } } else { WorkerMsg::Superseded { id } });
                }
                7 if !in_flight.is_empty() => {
                    let id = in_flight[rnd(in_flight.len() as u64) as usize];
                    let a = r.s.cancel(id);
                    r.actions.extend(a);
                    r.msg(g, WorkerMsg::Cancelled { id });
                }
                8 if rnd(10) == 0 => r.gone(g),
                9 => r.advance(ms(rnd(400))),
                10 if r.s.phase != Phase::Ready => r.make_ready(10.0),
                _ => r.advance(ms(1)),
            }
        }
        // drain: finish the engine and count endings
        let a = r.s.shutdown(r.now);
        r.actions.extend(a);
        let mut count = std::collections::HashMap::new();
        for (id, _) in r.finished() {
            *count.entry(id).or_insert(0) += 1;
        }
        for id in 1..=next_id {
            assert_eq!(count.get(&id), Some(&1), "request {id} ended {:?} times", count.get(&id));
        }
    }

    #[test]
    fn a_refused_launch_steps_down_at_once() {
        let mut r = Rig::ready(&GPU_LADDER);
        r.text(1, "abc");
        r.gone(1);
        assert_eq!(r.launches().last(), Some(&(2, Accelerator::Cuda)));
        // Not enough free video memory for the restart: Vulkan at once, not after three failed loads.
        let a = r.s.launch_refused(2, "not enough free video memory", r.now);
        r.actions.extend(a);
        assert_eq!(r.launches().last(), Some(&(3, Accelerator::Vulkan)));
        assert!(matches!(r.s.status().state, EngineState::Restarting { generation: 3, ref reason, .. }
            if reason.contains("not enough free video memory") && reason.contains("Cuda skipped, switching to Vulkan")));
        // A refusal of an older launch changes nothing.
        let a = r.s.launch_refused(2, "late", r.now);
        assert!(a.is_empty());
        let a = r.s.launch_refused(3, "not enough free video memory", r.now);
        r.actions.extend(a);
        assert_eq!(r.launches().last(), Some(&(4, Accelerator::Cpu)));
        // The text waits for the processor worker and goes out once it is ready.
        r.take();
        r.make_ready(10.0);
        assert_eq!(r.sent(), vec![(4, text_msg(1, "abc"))]);
        // On the last step a refusal stops the engine with the reason.
        let mut r = Rig::new(&[Accelerator::Vulkan]);
        let a = r.s.launch_refused(1, "not enough free video memory", r.now);
        r.actions.extend(a);
        assert!(matches!(r.s.status().state, EngineState::Stopped { ref reason } if reason.contains("no slower accelerator left")));
    }

    /// Three quick deaths of the current worker: on the last step of the ladder that is a stop for failures.
    fn crash_three_times(r: &mut Rig) {
        for _ in 0..3 {
            let g = r.s.generation();
            r.gone(g);
        }
    }

    fn stop_reason(r: &Rig) -> String {
        match r.s.status().state {
            EngineState::Stopped { reason } => reason,
            other => panic!("not stopped: {other:?}"),
        }
    }

    fn min(n: u64) -> Duration {
        Duration::from_secs(n * 60)
    }

    #[test]
    fn a_stop_for_failures_is_retried_after_a_pause_that_grows() {
        let mut r = Rig::ready(&[Accelerator::Cpu]);
        crash_three_times(&mut r);
        assert!(r.s.is_stopped());
        assert!(stop_reason(&r).ends_with("3 failures within 60 s on Cpu, no slower accelerator left; next start attempt in 1 min"), "{}", stop_reason(&r));
        assert_eq!(r.s.retry_at(), Some(r.now + min(1)));
        // a request during the pause ends at once with the reason, which names the next attempt
        r.take();
        r.text(1, "abc");
        assert!(matches!(&r.finished()[..], [(1, Outcome::Error(e))] if e.ends_with("next start attempt in 1 min")));
        // each further stop in a row waits longer: 1, 5, 15, then 60 min, and 60 again
        for (n, (pause, next)) in [(1, 5), (5, 15), (15, 60), (60, 60), (60, 60)].into_iter().enumerate() {
            let generation = r.s.generation();
            r.take();
            r.advance(min(pause) - ms(1));
            assert!(r.launches().is_empty(), "no start before the pause is over ({pause} min)");
            assert!(r.s.is_stopped());
            r.advance(ms(1));
            assert_eq!(r.launches(), vec![(generation + 1, Accelerator::Cpu)]);
            assert!(matches!(r.s.status().state, EngineState::Restarting { ref reason, .. }
                if reason == &format!("new start attempt {} after a stop for failures", n + 1)));
            assert_eq!(r.s.retry_at(), None);
            crash_three_times(&mut r);
            assert!(stop_reason(&r).ends_with(&format!("next start attempt in {next} min")), "after the {pause} min pause: {}", stop_reason(&r));
        }
        // the retried worker that comes up works as before
        r.take();
        r.advance(min(60));
        r.make_ready(10.0);
        r.text(2, "abc");
        assert_eq!(r.sent(), vec![(r.s.generation(), text_msg(2, "abc"))]);
    }

    #[test]
    fn steady_work_resets_the_pause() {
        let mut r = Rig::ready(&[Accelerator::Cpu]);
        crash_three_times(&mut r);
        r.advance(min(1));
        r.make_ready(10.0);
        // ready for less than ten minutes: the next stop waits the second pause
        r.advance(min(9));
        crash_three_times(&mut r);
        assert!(stop_reason(&r).ends_with("next start attempt in 5 min"), "{}", stop_reason(&r));
        r.advance(min(5));
        r.make_ready(10.0);
        // ten minutes ready without a failure: back to the first pause
        r.advance(min(10));
        crash_three_times(&mut r);
        assert!(stop_reason(&r).ends_with("next start attempt in 1 min"), "{}", stop_reason(&r));
    }

    #[test]
    fn a_retry_starts_from_the_top_of_the_ladder() {
        let mut r = Rig::ready(&GPU_LADDER);
        for _ in 0..3 {
            crash_three_times(&mut r);
        }
        assert!(stop_reason(&r).contains("on Cpu, no slower accelerator left; next start attempt in 1 min"));
        r.take();
        r.advance(min(1));
        assert_eq!(r.launches(), vec![(10, Accelerator::Cuda)]);
        assert_eq!(r.s.status().failures_in_window, 0);
        // the ladder steps down again as at the first start
        crash_three_times(&mut r);
        assert_eq!(r.launches().last(), Some(&(13, Accelerator::Vulkan)));
        // a refused launch on the last step is a stop for failures too: memory may free up
        let mut r = Rig::new(&[Accelerator::Vulkan]);
        let a = r.s.launch_refused(1, "not enough free video memory", r.now);
        r.actions.extend(a);
        assert!(stop_reason(&r).ends_with("Vulkan skipped, no slower accelerator left; next start attempt in 1 min"));
        r.take();
        r.advance(min(1));
        assert_eq!(r.launches(), vec![(2, Accelerator::Vulkan)]);
    }

    #[test]
    fn a_stop_for_another_reason_is_not_retried() {
        // a worker of another version: a new start would meet the same executable
        let mut r = Rig::new(&GPU_LADDER);
        r.msg(1, WorkerMsg::Hello { version: PROTOCOL_VERSION + 1, pid: 7 });
        assert!(r.s.is_stopped());
        assert_eq!(r.s.retry_at(), None);
        r.take();
        r.advance(min(120));
        assert!(r.launches().is_empty());
        // application exit while a retry waits: the retry is cancelled and the reason says why
        let mut r = Rig::ready(&[Accelerator::Cpu]);
        crash_three_times(&mut r);
        assert!(r.s.retry_at().is_some());
        let a = r.s.shutdown(r.now);
        r.actions.extend(a);
        assert_eq!(r.s.retry_at(), None);
        assert_eq!(stop_reason(&r), "engine shut down");
        r.take();
        r.advance(min(120));
        assert!(r.launches().is_empty());
    }

    #[test]
    fn three_compute_errors_in_a_row_end_the_worker() {
        let mut c = ComputeFailures::default();
        let decode = "llama_decode returned -3";
        assert_eq!(c.record(Err(decode)), None);
        assert_eq!(c.record(Err(decode)), None);
        assert_eq!(c.record(Ok(())), None, "a computed request resets the run");
        assert_eq!(c.record(Err(decode)), None);
        assert_eq!(c.record(Err("prompt of 5000 tokens leaves no room")), None, "a request error is not a device failure");
        assert_eq!(c.record(Err(decode)), None);
        assert_eq!(c.record(Err(decode)).as_deref(), Some("3 compute errors in a row, the last: llama_decode returned -3"));
        // The worker's exit reaches the supervisor as an error without id and the end of its process: a restart.
        let mut r = Rig::ready(&GPU_LADDER);
        r.text(1, "abc");
        r.msg(1, WorkerMsg::Error { id: None, message: "3 compute errors in a row, the last: llama_decode returned -3".into() });
        r.gone(1);
        assert!(matches!(r.s.status().state, EngineState::Restarting { generation: 2, ref reason, .. } if reason.contains("3 compute errors")));
    }

    #[test]
    fn the_log_fields_name_the_worker_start_its_accelerator_and_the_ready_worker() {
        use serde_json::json;
        let starting = EngineState::Starting { accelerator: Accelerator::Cuda, generation: 1 };
        assert_eq!(starting.log_fields(), json!({"engine":"starting","accelerator":"Cuda","generation":1}));
        let ready = EngineState::Ready { accelerator: Accelerator::Cuda, generation: 1, pid: 4242, info: ready_info(true, 20.0) };
        assert_eq!(ready.log_fields(), json!({"engine":"ready","accelerator":"Cuda","generation":1,"pid":4242,"device":"CUDA0"}));
        // the technical reports keep the state and the accelerator in the dictionary's case, not the generation, the pid
        // or the device (the receiver's schema is unchanged)
        let mut line = json!({"event": "runtime", "unix_ms": 1});
        line.as_object_mut().unwrap().extend(ready.log_fields().as_object().unwrap().clone());
        assert_eq!(crate::telemetry::event(&line), Some(json!({"event":"runtime","unix_ms":1,"engine":"ready","accelerator":"cuda"})));
        let restarting = EngineState::Restarting { accelerator: Accelerator::Vulkan, generation: 2, reason: "switching to Vulkan".into() };
        assert_eq!(
            restarting.log_fields(),
            json!({"engine":"restarting","accelerator":"Vulkan","generation":2,"reason":"switching to Vulkan"})
        );
        let stopped = EngineState::Stopped { reason: "no slower accelerator left".into() };
        assert_eq!(stopped.log_fields(), json!({"engine":"stopped","reason":"no slower accelerator left"}));
    }
}
