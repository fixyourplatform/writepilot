//! Probes on the machine:
//!
//! - [`probe_bundle`]: one short run of `writepilot-engine devices` per llama.cpp bundle, with a time limit, so a hung or
//!   crashing driver cannot hang the application; the result is the devices with their memory or the reason for refusal.
//! - [`type_text`]: typing a text letter by letter through the engine client: a letter that is the
//!   next letter of the shown suggestion does not call the model; for the others the time from the "key press" to the
//!   first whole word of the suggestion is measured.
//! - [`typing_probe`]: an engine for one configuration, ready, then [`type_text`] over several texts: the speed probe of
//!   the choice ([`PROBE_TEXTS`]) and the building block for measurement runs with other texts and settings.
//! - [`type_paced`]: typing at a constant step that does not wait for suggestions, optionally with a Rewrite kept
//!   running all the time, and [`rewrite_run`]: one Rewrite with its timing and an optional cancel (the measurements of
//!   `examples/bench.rs`).

use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;
use writepilot_core::protocol::{Outcome, ReadyInfo};
use writepilot_core::select::Accelerator;
use writepilot_core::setup::{BundleProbe, ProbedDevice, TypingStats, backend_prefix};
use writepilot_core::supervisor::{EngineState, Event};
use writepilot_core::text::Shown;

use crate::client::{Client, ClientConfig};

/// `CREATE_NO_WINDOW`: the probe process gets no console window.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// `CREATE_SUSPENDED`: the probe process runs only once it is in its job object.
const CREATE_SUSPENDED: u32 = 0x0000_0004;

/// Time for one bundle probe. Loading a bundle took 0.3–0.9 s in measurements (CUDA initialisation the longest);
/// a driver that has not answered in 20 s is treated as hung.
pub const BUNDLE_PROBE_TIMEOUT: Duration = Duration::from_secs(20);

/// The built-in text of the speed probe: English and Russian, 100 letters together. No user text ever goes into the
/// probe, and these strings are all it types.
pub const PROBE_TEXTS: [&str; 2] = ["Thanks for the update, I will send the report soon.", "Добрый день! Спасибо за ответ, созвонимся завтра."];

/// Time from launch to `ready` in a speed probe: model load and warm-up, with room for the first Vulkan warm-up
/// (9–22 s measured).
pub const READY_TIMEOUT: Duration = Duration::from_secs(120);

/// Time for one suggestion in a speed probe; a slower one fails the probe instead of hanging it.
pub const KEY_TIMEOUT: Duration = Duration::from_secs(30);

/// Runs `exe devices --lib <lib> [--cudart <dir>]` with a time limit and turns its output into a [`BundleProbe`].
/// Never fails: a missing directory, a crash, a hang and a bundle without devices of its backend all end up in
/// `failure`.
pub fn probe_bundle(exe: &Path, accelerator: Accelerator, lib: &Path, cudart: Option<&Path>, timeout: Duration) -> BundleProbe {
    let mut probe = BundleProbe { accelerator, lib: lib.to_path_buf(), cudart: cudart.map(Path::to_path_buf), devices: Vec::new(), failure: None };
    match run_devices(exe, lib, cudart, timeout) {
        Err(e) => probe.failure = Some(e),
        Ok(v) => {
            if let Some(e) = v["error"].as_str() {
                probe.failure = Some(e.to_string());
                return probe;
            }
            probe.devices = v["devices"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|d| ProbedDevice {
                            name: d["name"].as_str().unwrap_or_default().to_string(),
                            description: d["description"].as_str().unwrap_or_default().to_string(),
                            kind: d["type"].as_str().unwrap_or_default().to_string(),
                            free_bytes: d["free_bytes"].as_u64().unwrap_or(0),
                            total_bytes: d["total_bytes"].as_u64().unwrap_or(0),
                        })
                        .collect()
                })
                .unwrap_or_default();
            let prefix = backend_prefix(accelerator).to_lowercase();
            let has_own = probe.devices.iter().any(|d| d.name.to_lowercase().starts_with(&prefix));
            if !has_own {
                probe.failure = Some(no_device_reason(accelerator, &v["backend_dlls"]));
            }
        }
    }
    probe
}

/// Why a bundle registered no device of its backend: the Windows error of its backend DLL, as `devices` reports it.
fn no_device_reason(accelerator: Accelerator, dlls: &Value) -> String {
    let dll = match accelerator {
        Accelerator::Cuda => "ggml-cuda.dll",
        Accelerator::Vulkan => "ggml-vulkan.dll",
        Accelerator::Cpu => return "the processor backend registered no device".into(),
    };
    let what = match dlls.get(dll).and_then(Value::as_str) {
        None => format!("{dll} is not in the bundle"),
        Some("loads") => format!("{dll} loads but found no device (driver missing or too old)"),
        Some(err) => format!("{dll} does not load: {err}"),
    };
    format!("no {} device: {what}", backend_prefix(accelerator))
}

fn run_devices(exe: &Path, lib: &Path, cudart: Option<&Path>, timeout: Duration) -> Result<Value, String> {
    let mut cmd = Command::new(exe);
    cmd.arg("devices").arg("--lib").arg(lib);
    if let Some(c) = cudart {
        cmd.arg("--cudart").arg(c);
    }
    let (status, out) = run_with_timeout(cmd, timeout)?;
    match serde_json::from_str::<Value>(out.trim()) {
        Ok(v) => Ok(v),
        Err(_) => Err(format!("the bundle probe ended with {status} without a result (crashed while loading?)")),
    }
}

/// How long a killed process is waited for before giving up on it.
pub const EXIT_WAIT: Duration = Duration::from_secs(5);

/// Runs `cmd` without a window and without input, collects its standard output, and kills it if it has not ended
/// within `timeout` (a hung driver must not hang the caller).
///
/// The process runs in a job object that ends it when this process ends in any way (Quit, a kill, a crash, an update)
/// and when this function returns: a probe never outlives the program that started it.
pub fn run_with_timeout(mut cmd: Command, timeout: Duration) -> Result<(std::process::ExitStatus, String), String> {
    // Declared first, dropped last: closing it ends whatever is still running in it.
    let job = crate::process::kill_on_close_job()?;
    let spawned = {
        let _spawning = crate::process::spawn_lock();
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED).spawn()
    };
    let mut child = spawned.map_err(|e| format!("cannot start {:?}: {e}", cmd.get_program()))?;
    if let Err(e) = crate::process::adopt_suspended(&job, &child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("cannot start {:?}: {e}", cmd.get_program()));
    }
    let mut stdout = child.stdout.take().ok_or("no stdout")?;
    // Read in a thread: a full pipe must not block the child while this thread waits for it.
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() >= timeout => {
                let _ = child.kill();
                // A process stuck in a driver call may take a while to go; wait for it (its video memory is freed only
                // then), but not for ever.
                let killed = Instant::now();
                while matches!(child.try_wait(), Ok(None)) && killed.elapsed() < EXIT_WAIT {
                    std::thread::sleep(Duration::from_millis(20));
                }
                return Err(format!("the bundle probe did not finish within {} ms (hung driver?)", timeout.as_millis()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("waiting for the bundle probe: {e}")),
        }
    };
    Ok((status, reader.join().unwrap_or_default()))
}

/// Typing of one text.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct TypingRun {
    pub keys: u32,
    pub model_calls: u32,
    pub skipped: u32,
    /// Milliseconds from sending the text to the first whole word, for model calls that produced one.
    pub first_word_ms: Vec<f64>,
    /// Milliseconds from sending the text to the whole suggestion, for every model call.
    pub full_ms: Vec<f64>,
    /// Model calls whose suggestion had no whole word.
    pub no_word: u32,
}

/// Reads client events until the engine is ready. A restart or a stop is a failure: in a probe a worker that fails once
/// is a device that does not work.
pub fn wait_ready(client: &Client, timeout: Duration) -> Result<ReadyInfo, String> {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match client.events().recv_timeout(left) {
            Ok(Event::State(EngineState::Ready { info, .. })) => return Ok(info),
            Ok(Event::State(EngineState::Restarting { reason, .. } | EngineState::Stopped { reason })) => return Err(format!("engine failed to start: {reason}")),
            Ok(_) => {}
            Err(_) => return Err(format!("engine not ready within {} s", timeout.as_secs())),
        }
    }
}

/// Types `text` letter by letter into a ready `client` from an empty field. A letter that continues the shown
/// suggestion only shortens it; any other letter sends the text so far and waits for its suggestion (first whole word,
/// then the end), which becomes the shown one. Events of other requests are ignored.
pub fn type_text(client: &Client, text: &str, key_timeout: Duration) -> Result<TypingRun, String> {
    type_text_after(client, "", text, key_timeout)
}

/// [`type_text`] after an unchanged `prefix` in the field (instructions and earlier text before the typed part, as in
/// the product's request layout): every request carries `prefix` and the letters of `text` typed so far; only the
/// letters of `text` are counted as keys.
pub fn type_text_after(client: &Client, prefix: &str, text: &str, key_timeout: Duration) -> Result<TypingRun, String> {
    let mut run = TypingRun::default();
    let mut shown = Shown::default();
    for (i, c) in text.char_indices() {
        let typed = format!("{prefix}{}", &text[..i + c.len_utf8()]);
        let typed = typed.as_str();
        run.keys += 1;
        if shown.advance(typed).is_some() {
            run.skipped += 1;
            continue;
        }
        run.model_calls += 1;
        let sent = Instant::now();
        let id = client.text(typed);
        let deadline = sent + key_timeout;
        let mut first = None;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match client.events().recv_timeout(left) {
                Ok(Event::Word { id: w, .. }) if w == id => {
                    if first.is_none() {
                        first = Some(sent.elapsed());
                    }
                }
                Ok(Event::Finished { id: f, outcome }) if f == id => {
                    match outcome {
                        Outcome::Done { text } => shown.show(&text),
                        other => return Err(format!("suggestion for key {} ended with {other:?}", run.keys)),
                    }
                    run.full_ms.push(sent.elapsed().as_secs_f64() * 1000.0);
                    break;
                }
                Ok(Event::State(EngineState::Restarting { reason, .. } | EngineState::Stopped { reason })) => {
                    return Err(format!("engine failed during typing: {reason}"));
                }
                Ok(_) => {}
                Err(_) => return Err(format!("no suggestion within {} ms at key {}", key_timeout.as_millis(), run.keys)),
            }
        }
        match first {
            Some(t) => run.first_word_ms.push(t.as_secs_f64() * 1000.0),
            None => run.no_word += 1,
        }
    }
    Ok(run)
}

/// A Rewrite request for [`type_paced`] and [`rewrite_run`].
#[derive(Debug, Clone)]
pub struct RewriteLoad {
    pub instruction: String,
    pub text: String,
    pub max_tokens: u32,
}

/// One Rewrite as the client saw it.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RewriteRun {
    /// From sending to the first piece of text (the prompt is read by then).
    pub first_token_ms: Option<f64>,
    /// `token` events: one per output token that completed some text.
    pub pieces: u32,
    pub chars: usize,
    /// From sending to the ending.
    pub total_ms: f64,
    /// `done`, `cancelled`, `superseded` or `error: …`.
    pub outcome: String,
    /// From the cancel call to the ending, when the run was cancelled.
    pub cancel_to_end_ms: Option<f64>,
}

impl RewriteRun {
    /// Output speed after the first piece, pieces per second.
    pub fn pieces_per_s(&self) -> Option<f64> {
        let first = self.first_token_ms?;
        let gen_s = (self.total_ms - first) / 1000.0;
        (self.pieces > 1 && gen_s > 0.0).then(|| f64::from(self.pieces - 1) / gen_s)
    }
}

fn outcome_name(o: &Outcome) -> String {
    match o {
        Outcome::Done { .. } => "done".into(),
        Outcome::Superseded => "superseded".into(),
        Outcome::Cancelled => "cancelled".into(),
        // the load's bound of new tokens was reached: the variant is refused as cut off
        Outcome::Error(e) if e == writepilot_core::portion::VARIANT_CUT => "bound".into(),
        Outcome::Error(e) => format!("error: {e}"),
    }
}

/// When [`rewrite_run`] cancels its Rewrite.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CancelAt {
    /// This long after sending (while the prompt is read, if it is shorter than the time to the first piece).
    After(Duration),
    /// After this many pieces of output.
    Pieces(u32),
}

/// Sends one Rewrite to a ready `client` and follows it to its ending; with `cancel`, cancels it at that point and
/// measures how long the cancel took.
pub fn rewrite_run(client: &Client, load: &RewriteLoad, cancel: Option<CancelAt>, timeout: Duration) -> Result<RewriteRun, String> {
    let sent = Instant::now();
    let id = client.rewrite(&load.instruction, &load.text, load.max_tokens);
    let mut run = RewriteRun::default();
    let mut cancelled_at: Option<Instant> = None;
    let deadline = sent + timeout;
    loop {
        let mut wait = deadline.saturating_duration_since(Instant::now());
        if let (Some(CancelAt::After(d)), None) = (cancel, cancelled_at) {
            let at = sent + d;
            let now = Instant::now();
            if now >= at {
                client.cancel(id);
                cancelled_at = Some(now);
            } else {
                wait = wait.min(at - now);
            }
        }
        match client.events().recv_timeout(wait) {
            Ok(Event::Token { id: t, text }) if t == id => {
                if run.first_token_ms.is_none() {
                    run.first_token_ms = Some(sent.elapsed().as_secs_f64() * 1000.0);
                }
                run.pieces += 1;
                run.chars += text.chars().count();
                if let (Some(CancelAt::Pieces(n)), None) = (cancel, cancelled_at) {
                    if run.pieces >= n {
                        client.cancel(id);
                        cancelled_at = Some(Instant::now());
                    }
                }
            }
            Ok(Event::Finished { id: f, outcome }) if f == id => {
                run.total_ms = sent.elapsed().as_secs_f64() * 1000.0;
                run.outcome = outcome_name(&outcome);
                run.cancel_to_end_ms = cancelled_at.map(|c| c.elapsed().as_secs_f64() * 1000.0);
                return Ok(run);
            }
            Ok(Event::State(EngineState::Restarting { reason, .. } | EngineState::Stopped { reason })) => {
                return Err(format!("engine failed during a Rewrite: {reason}"));
            }
            Ok(_) => {}
            Err(_) if Instant::now() >= deadline => return Err(format!("Rewrite not finished within {} s", timeout.as_secs())),
            Err(_) => {}
        }
    }
}

/// What happened to one model call of [`type_paced`].
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct PacedCall {
    /// Index of the key (letter of the typed text) that sent the call.
    pub key: u32,
    /// From the key press to the first whole word.
    pub first_word_ms: Option<f64>,
    /// From the key press to the ending.
    pub end_ms: f64,
    /// `done`, `superseded` (a newer key replaced it), `cancelled`, `error: …`.
    pub outcome: String,
}

/// Typing at a constant step.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct PacedRun {
    pub keys: u32,
    pub model_calls: u32,
    pub skipped: u32,
    pub step_ms: f64,
    /// Latest a key was sent after its scheduled time: the wait between keys ends on the system timer tick (up to
    /// 15.6 ms on Windows), so keys come a little late; times are measured from the moment a key was sent.
    pub late_ms_max: f64,
    pub calls: Vec<PacedCall>,
    /// Rewrites that ended while typing went on (the one cancelled at the end of typing is not among them).
    pub rewrites: Vec<RewriteRun>,
    pub wall_ms: f64,
}

impl PacedRun {
    /// Times to the first word of the calls that got one.
    pub fn first_word_ms(&self) -> Vec<f64> {
        self.calls.iter().filter_map(|c| c.first_word_ms).collect()
    }

    /// Calls replaced by a newer key before their first word: those keys never got a suggestion.
    pub fn superseded_without_word(&self) -> u32 {
        self.calls.iter().filter(|c| c.first_word_ms.is_none() && c.outcome == "superseded").count() as u32
    }

    /// Calls that ended `done` without a whole word.
    pub fn done_without_word(&self) -> u32 {
        self.calls.iter().filter(|c| c.first_word_ms.is_none() && c.outcome == "done").count() as u32
    }

    /// Calls whose first word came no later than `limit` after the key press.
    pub fn first_word_within(&self, limit: Duration) -> u32 {
        let l = limit.as_secs_f64() * 1000.0;
        self.calls.iter().filter(|c| c.first_word_ms.is_some_and(|t| t <= l)).count() as u32
    }
}

/// A call in flight.
struct Live {
    id: u64,
    key: usize,
    pressed: Instant,
    /// The field when the call was sent; the suggestion continues it.
    typed: String,
    first: Option<f64>,
}

/// The rest of `suggestion` (made for `sent`) after the letters typed since (`now`); `None` if they disagree.
fn rest_after<'a>(sent: &str, now: &str, suggestion: &'a str) -> Option<&'a str> {
    let typed_since = now.strip_prefix(sent)?;
    suggestion.strip_prefix(typed_since)
}

/// Types `text` after `prefix` (see [`type_text_after`]) at a constant `step` into a ready `client`: key `k` is pressed
/// at `start + k * step` whether or not the previous suggestion has arrived, so a stale suggestion is superseded by
/// the next key, as in the product. A key that is the next letter of the shown suggestion does not call the model;
/// words of the newest call are shown as they arrive. Times are measured from the moment the key is sent. The keys
/// are scheduled by deadline in this thread rather than sent from a second one: `Client` is used from one thread, and
/// its calls never block, so a key is never held up by a suggestion; it can only come up to one timer tick late
/// ([`PacedRun::late_ms_max`]), and an event wakes the wait at once.
///
/// With `rewrite`, a Rewrite is sent before the first key and sent again each time one ends while keys remain, so
/// every key finds one running; the one still running when the last suggestion has ended is cancelled.
pub fn type_paced(client: &Client, prefix: &str, text: &str, step: Duration, rewrite: Option<&RewriteLoad>, key_timeout: Duration) -> Result<PacedRun, String> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut run = PacedRun { step_ms: step.as_secs_f64() * 1000.0, ..PacedRun::default() };
    let mut shown = Shown::default();
    let mut field = prefix.to_string();
    let mut open: Vec<Live> = Vec::new();
    let mut latest: Option<u64> = None;
    let start_rw = |client: &Client| rewrite.map(|r| (client.rewrite(&r.instruction, &r.text, r.max_tokens), Instant::now(), RewriteRun::default()));
    let mut rw = start_rw(client);
    let start = Instant::now();
    let mut next = 0usize;
    loop {
        let now = Instant::now();
        let press_at = |k: usize| start + step * k as u32;
        if next < chars.len() && now >= press_at(next) {
            run.late_ms_max = run.late_ms_max.max((now - press_at(next)).as_secs_f64() * 1000.0);
            let (i, c) = chars[next];
            field = format!("{prefix}{}", &text[..i + c.len_utf8()]);
            run.keys += 1;
            if shown.advance(&field).is_some() {
                run.skipped += 1;
            } else {
                run.model_calls += 1;
                shown.clear();
                let id = client.text(&field);
                latest = Some(id);
                open.push(Live { id, key: next, pressed: now, typed: field.clone(), first: None });
            }
            next += 1;
            continue;
        }
        if next >= chars.len() && open.is_empty() {
            break;
        }
        let wait = if next < chars.len() {
            press_at(next).saturating_duration_since(now)
        } else {
            let deadline = press_at(chars.len() - 1) + key_timeout;
            if now >= deadline {
                return Err(format!("suggestions not finished within {} ms after the last key", key_timeout.as_millis()));
            }
            deadline - now
        };
        let Ok(ev) = client.events().recv_timeout(wait) else { continue };
        match ev {
            Event::Word { id, text: words } => {
                let at = Instant::now();
                if let Some(l) = open.iter_mut().find(|l| l.id == id) {
                    if l.first.is_none() {
                        l.first = Some((at - l.pressed).as_secs_f64() * 1000.0);
                    }
                    if latest == Some(id) {
                        match rest_after(&l.typed, &field, &words) {
                            Some(rest) => shown.show(rest),
                            None => shown.clear(),
                        }
                    }
                }
            }
            Event::Token { id, text: piece } => {
                if let Some((_, sent, w)) = rw.as_mut().filter(|(r, _, _)| *r == id) {
                    if w.first_token_ms.is_none() {
                        w.first_token_ms = Some(sent.elapsed().as_secs_f64() * 1000.0);
                    }
                    w.pieces += 1;
                    w.chars += piece.chars().count();
                }
            }
            Event::Finished { id, outcome } if rw.as_ref().is_some_and(|(r, _, _)| *r == id) => {
                let (_, sent, mut r) = rw.take().expect("checked above");
                r.total_ms = sent.elapsed().as_secs_f64() * 1000.0;
                r.outcome = outcome_name(&outcome);
                run.rewrites.push(r);
                if next < chars.len() {
                    rw = start_rw(client);
                }
            }
            Event::Finished { id, outcome } => {
                let end = Instant::now();
                if let Some(p) = open.iter().position(|l| l.id == id) {
                    let l = open.remove(p);
                    if let Outcome::Error(e) = &outcome {
                        return Err(format!("suggestion for key {} failed: {e}", l.key + 1));
                    }
                    if let (Outcome::Done { text: s }, true) = (&outcome, latest == Some(id)) {
                        match rest_after(&l.typed, &field, s) {
                            Some(rest) => shown.show(rest),
                            None => shown.clear(),
                        }
                    }
                    run.calls.push(PacedCall { key: l.key as u32, first_word_ms: l.first, end_ms: (end - l.pressed).as_secs_f64() * 1000.0, outcome: outcome_name(&outcome) });
                }
            }
            Event::State(EngineState::Restarting { reason, .. } | EngineState::Stopped { reason }) => {
                return Err(format!("engine failed during typing: {reason}"));
            }
            _ => {}
        }
    }
    if let Some((id, _, _)) = rw {
        client.cancel(id);
        let deadline = Instant::now() + key_timeout;
        loop {
            match client.events().recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Event::Finished { id: f, .. }) if f == id => break,
                Ok(Event::State(EngineState::Restarting { reason, .. } | EngineState::Stopped { reason })) => {
                    return Err(format!("engine failed while cancelling the Rewrite: {reason}"));
                }
                Ok(_) => {}
                Err(_) => return Err("the Rewrite did not end after its cancel".into()),
            }
        }
    }
    run.calls.sort_by_key(|c| c.key);
    run.wall_ms = start.elapsed().as_secs_f64() * 1000.0;
    Ok(run)
}

/// A typing probe of one configuration.
#[derive(Debug, Clone)]
pub struct ProbeResult {
    pub ready: ReadyInfo,
    /// Time from starting the client to `ready`.
    pub start_ms: f64,
    pub runs: Vec<TypingRun>,
    /// All runs together.
    pub stats: TypingStats,
}

/// Starts an engine with `cfg` (normally one launch: the device to measure), waits for `ready`, types every text from
/// an empty field, and stops the engine. The client, the worker process and the request path are those of the product.
pub fn typing_probe(cfg: ClientConfig, texts: &[&str], ready_timeout: Duration, key_timeout: Duration) -> Result<ProbeResult, String> {
    let started = Instant::now();
    let client = Client::start(cfg)?;
    let ready = wait_ready(&client, ready_timeout)?;
    let start_ms = started.elapsed().as_secs_f64() * 1000.0;
    let mut runs = Vec::new();
    for text in texts {
        runs.push(type_text(&client, text, key_timeout)?);
    }
    let sum = |f: fn(&TypingRun) -> u32| runs.iter().map(f).sum::<u32>();
    let samples: Vec<f64> = runs.iter().flat_map(|r| r.first_word_ms.iter().copied()).collect();
    let mut stats = TypingStats::new(sum(|r| r.keys), sum(|r| r.model_calls), sum(|r| r.skipped), samples);
    stats.prompt_tokens_per_s = ready.prompt_tokens_per_s;
    stats.model_load_ms = ready.model_load_ms;
    stats.warmup_ms = ready.warmup_ms;
    Ok(ProbeResult { ready, start_ms, runs, stats })
}
