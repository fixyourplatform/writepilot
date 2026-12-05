//! Engine tests on the CPU build of llama.cpp b12110: Qwen3 0.6B Q8_0 for speed, Gemma 4 E2B for the deep rollback.
//! Paths can be overridden with WRITEPILOT_LLAMA_DIR, WRITEPILOT_TEST_MODEL and WRITEPILOT_GEMMA_MODEL. A missing file
//! fails the test with its name: these tests never pass without the model. Tests are serialised by LOCK (one model at
//! a time in memory, results on the processor are exact only with the same thread count).

use std::collections::HashMap;
use std::ffi::{c_char, c_void};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First,
    Thread32Next,
};
use windows::Win32::System::Threading::{
    OpenProcess, OpenThread, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, SuspendThread, THREAD_SUSPEND_RESUME, TerminateProcess, WaitForSingleObject,
};
use writepilot_core::catalog::PromptFormat;
use writepilot_core::protocol::{Alternative, Outcome};
use writepilot_core::select::Accelerator;
use writepilot_core::supervisor::{EngineState, Event};
use writepilot_engine::client::{Client, ClientConfig, Launch};
use writepilot_engine::ffi::{self, Api};
use writepilot_engine::model::{self, Key, Loaded, ModelOptions, RewriteJob, Session, Step};

static LOCK: Mutex<()> = Mutex::new(());

const THREADS: i32 = 4;
const CTX: u32 = 1024;
const BATCH: u32 = 256;

fn lock() -> std::sync::MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn path(var: &str, default: &str) -> PathBuf {
    let p = std::path::absolute(std::env::var(var).unwrap_or_else(|_| default.to_string())).unwrap();
    assert!(p.exists(), "required file missing: {} (set {var} to the file)", p.display());
    p
}

fn lib_dir() -> PathBuf {
    path("WRITEPILOT_LLAMA_DIR", concat!(env!("CARGO_MANIFEST_DIR"), r"\..\..\..\writepilot-data\llama\b12110\cpu"))
}

fn qwen() -> PathBuf {
    path("WRITEPILOT_TEST_MODEL", concat!(env!("CARGO_MANIFEST_DIR"), r"\..\..\..\writepilot-data\models\Qwen3-0.6B-Q8_0.gguf"))
}

fn gemma() -> PathBuf {
    path("WRITEPILOT_GEMMA_MODEL", concat!(env!("CARGO_MANIFEST_DIR"), r"\..\..\..\writepilot-data\models\gemma-4-E2B-it-Q4_0.gguf"))
}

unsafe extern "C" fn quiet(_level: i32, _text: *const c_char, _user: *mut c_void) {}

fn api() -> &'static Api {
    ffi::bundle(&lib_dir(), None, Some(quiet)).expect("llama.dll of b12110 loads")
}

fn opts() -> ModelOptions {
    ModelOptions { device: None, n_ctx: CTX, n_batch: BATCH, n_threads: THREADS }
}

fn load_qwen() -> Loaded {
    model::load(api(), &qwen(), &opts()).expect("model loads")
}

fn raw_head(m: &Loaded) -> model::Head {
    model::head(&m.suggest, PromptFormat::Raw, "")
}

// ---------------------------------------------------------------------------------------------------------------
// In one process

#[test]
fn mid_word_english_starts_with_missing_letters() {
    let _g = lock();
    let mut m = load_qwen();
    let h = raw_head(&m);
    let s = m.suggest.suggest(&h, "Thank you for your message. I will reply tomor", true).unwrap();
    assert!(s.text.starts_with("row"), "suggestion {:?}", s.text);
    let s = m.suggest.suggest(&h, "Please find the attached docu", true).unwrap();
    assert!(s.text.starts_with("ment"), "suggestion {:?}", s.text);
}

#[test]
fn long_completion_length_goes_past_six_words() {
    let _g = lock();
    let mut m = load_qwen();
    let h = raw_head(&m);
    let typed = "Monday, Tuesday, Wednesday, Thursday, Friday, Saturday, Sunday, Monday, Tuesday,";
    let words = |t: &str| writepilot_core::text::scan_words_max(t, 100).0;
    let mut go = |max: usize| m.suggest.suggest_with(&h, "", typed, max, true, &mut |_| true, &mut || {}).unwrap().text;
    let medium = go(6);
    let long = go(12);
    let short = go(3);
    assert!(words(&medium) <= 6, "medium {medium:?}");
    assert!(words(&long) > 6, "long {long:?}");
    assert!(words(&short) <= 3, "short {short:?}");
    assert!(long.starts_with(medium.as_str()), "the same greedy continuation, cut later: {medium:?} / {long:?}");
}

#[test]
fn stable_start_is_never_cut_only_the_typed_text() {
    let _g = lock();
    let m = load_qwen();
    let h = raw_head(&m);
    let stable = format!("{}\n\n", "I answer customer letters politely. ".repeat(10));
    let typed = "and then we talked about the weather for a while ".repeat(200);
    let mut st = m.suggest.tokenize(&stable, false, false);
    st.extend_from_slice(&h.bridge);
    let ty = m.suggest.tokenize(&typed, false, false);
    let n = h.start.len();
    assert!(n + st.len() + ty.len() > CTX as usize, "the test needs a text longer than the context");
    let p = m.suggest.suggestion_prompt(&h, &stable, &typed, writepilot_core::text::MAX_TOKENS).unwrap();
    assert_eq!(&p[..n], &h.start[..]);
    assert_eq!(&p[n..n + st.len()], &st[..], "the context blocks and the bridge are whole");
    let kept = &p[n + st.len()..];
    assert!(!kept.is_empty() && kept.len() < ty.len());
    assert_eq!(kept, &ty[ty.len() - kept.len()..], "only the start of the typed text is cut");
    assert!(p.len() + writepilot_core::text::MAX_TOKENS < CTX as usize);
}

#[test]
fn mid_word_russian_starts_with_missing_letters() {
    let _g = lock();
    let mut m = load_qwen();
    let h = raw_head(&m);
    let s = m.suggest.suggest(&h, "Добрый день! Спасибо за ваше пись", true).unwrap();
    assert!(s.text.starts_with("мо"), "suggestion {:?}", s.text);
    // whatever the model prefers, the first letters must continue the typed word, not start a new one
    for typed in ["Мы обсудили это на встре", "Пришлите, пожалуйста, PDF-фай"] {
        let s = m.suggest.suggest(&h, typed, true).unwrap();
        assert!(s.text.chars().next().is_some_and(char::is_alphabetic), "typed {typed:?}: suggestion {:?}", s.text);
        assert!(!s.text.starts_with(' '), "typed {typed:?}: suggestion {:?}", s.text);
    }
}

#[test]
fn rollback_matches_full_recompute() {
    let _g = lock();
    let mut m = load_qwen();
    let h = raw_head(&m);
    // forward typing, then a correction that diverges in the middle, then forward again
    let steps = [
        "Hello Anna, I wanted to",
        "Hello Anna, I wanted to ask",
        "Hello Anna, I wanted to ask whether the rep",
        "Hello Anna, I wa",
        "Hello Anna, I was thinking",
        "Hello Anna, I was thinking about the",
    ];
    let incremental: Vec<_> = steps.iter().map(|s| m.suggest.suggest(&h, s, true).unwrap()).collect();
    assert!(m.suggest.cache.rm_calls >= 3, "{:?}", m.suggest.cache);
    assert_eq!(m.suggest.cache.rm_failed, 0, "{:?}", m.suggest.cache);
    assert!(incremental[1].sync.reused > 0 && incremental[4].sync.reused > 0);
    let mut fresh = load_qwen();
    for (s, inc) in steps.iter().zip(&incremental) {
        let full = fresh.suggest.suggest(&h, s, false).unwrap();
        assert_eq!(inc.text, full.text, "typed {s:?}");
        assert!(!full.text.is_empty(), "typed {s:?}");
    }
}

/// Gemma 4 has a sliding window of 512 tokens on part of its layers. Without `swa_full` those layers keep only the
/// last `512 x sequences + batch` positions (3584 in the suggestion context with its 6 sequences), and a rollback
/// behind that reports success but leaves the state corrupted. Here, in the product's context of 4096,
/// about 3700 tokens are read and then rolled back to the first few hundred, much deeper than 600 tokens; the
/// suggestion and the logits must equal those after reading the same text from scratch.
///
/// The logits after a correct rollback still differ a little from a full recompute (the batch shape: up to 0.35 in an
/// earlier measurement, 0.5-0.8 seen here), so the step texts are ones where the model has a clear leader at every token of the
/// suggestion: with every logit off by less than `MAX_DIFF`, the best and the second token swap places only if their
/// gap is below `2 x MAX_DIFF`. On a near tie ("Then we" gave " will finalize it together." / " will prioritize them."
/// on a gap under 0.5) the texts may differ with a correct state, and the test would say nothing about the rollback.
#[test]
fn gemma_rollback_deeper_than_600_tokens_matches_full_recompute() {
    let _g = lock();
    let o = ModelOptions { device: None, n_ctx: 4096, n_batch: 512, n_threads: 8 };
    let mut m = model::load(api(), &gemma(), &o).expect("Gemma 4 E2B loads");
    let h = model::head(&m.suggest, PromptFormat::Turn, "gemma-4-E2B-it-Q4_0.gguf");
    let base = include_str!("data/context-en.txt").trim();
    let words: Vec<&str> = base.split_whitespace().collect();
    let mut long = String::new();
    let mut i = 0;
    while h.start.len() + h.request.len() + h.bridge.len() + m.suggest.tokenize(&long, false, false).len() < 3700 {
        for _ in 0..40 {
            if !long.is_empty() {
                long.push(' ');
            }
            long.push_str(words[i % words.len()]);
            i += 1;
        }
    }
    let mut cut = long.len() * 8 / 100;
    while !long.is_char_boundary(cut) {
        cut -= 1;
    }
    let cut = long[..cut].rfind(' ').unwrap();
    // they end in punctuation: nothing is rolled back to a word start, the suggestion is the plain best path
    let steps = [
        format!("{long} Ten, nine, eight, seven,"),
        format!("{} Monday, Tuesday, Wednesday,", &long[..cut]),
        format!("{} Monday, Tuesday, Wednesday, Thursday,", &long[..cut]),
    ];
    let mut incremental = Vec::new();
    let mut depth = 0;
    for (i, s) in steps.iter().enumerate() {
        let before = m.suggest.cached_tokens().len();
        let r = m.suggest.suggest(&h, s, true).unwrap();
        if i == 1 {
            depth = before - r.sync.reused;
        }
        incremental.push((r, m.suggest.prompt_logits().to_vec()));
    }
    let cache = m.suggest.cache.clone();
    assert!(depth > 3000, "rollback of only {depth} tokens; cache {cache:?}");
    assert_eq!(cache.rm_failed, 0, "the rollback itself must work here, not fall back to a full recompute: {cache:?}");
    assert!(incremental[1].0.sync.reused > 50, "the shared start was not reused: {:?}", incremental[1].0.sync);
    // logits depend a little on the batch shape; a corrupted state differs by 1.8-4.5
    const MAX_DIFF: f32 = 1.0;
    for (s, (inc, inc_logits)) in steps.iter().zip(&incremental) {
        let full = m.suggest.suggest(&h, s, false).unwrap();
        let diff = inc_logits.iter().zip(m.suggest.prompt_logits()).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
        eprintln!("gemma rollback {depth} tokens: max logit difference {diff:.3}, cache {cache:?}");
        assert!(diff < MAX_DIFF, "logits after a rollback of {depth} tokens differ from a full recompute by {diff}");
        assert!(!full.text.is_empty());
        let (walk, gaps) = greedy_gaps(&mut m.suggest, &h, s, &full.text);
        eprintln!("  {:?}: gaps {gaps:?}", full.text);
        assert!(walk.starts_with(&full.text), "the best path {walk:?} is not the suggestion {:?}", full.text);
        assert!(gaps.iter().all(|g| g.1 > 2.0 * MAX_DIFF), "no clear leader in {:?}, the step text must change: {gaps:?}", full.text);
        assert_eq!(inc.text, full.text, "rollback of {depth} tokens, cache {cache:?}");
    }
}

/// The greedy path of a suggestion read from scratch for `typed` (which must end where nothing is rolled back, so the
/// path is the plain best token at each step), as long as it takes to cover `want`: each token with the gap between
/// its logit and the second best one.
fn greedy_gaps(e: &mut model::Engine, h: &model::Head, typed: &str, want: &str) -> (String, Vec<(String, f32)>) {
    assert_eq!(writepilot_core::text::split_tail(typed).1, "", "typed {typed:?} would be rolled back to a word start");
    let p = e.suggestion_prompt(h, "", typed, writepilot_core::text::token_budget(writepilot_core::text::MAX_WORDS)).unwrap();
    e.sync(&p, false, &mut || {}).unwrap();
    let (mut text, mut gaps) = (String::new(), Vec::new());
    while text.len() < want.len().max(1) && gaps.len() < writepilot_core::text::MAX_TOKENS {
        let l = if gaps.is_empty() { e.prompt_logits().to_vec() } else { e.logits(-1).to_vec() };
        let (mut best, mut second) = ((0usize, f32::MIN), f32::MIN);
        for (t, &v) in l.iter().enumerate() {
            if v > best.1 {
                second = best.1;
                best = (t, v);
            } else if v > second {
                second = v;
            }
        }
        let piece = String::from_utf8_lossy(e.piece(best.0 as ffi::Token)).into_owned();
        text.push_str(&piece);
        gaps.push((piece, best.1 - second));
        e.push(best.0 as ffi::Token).unwrap();
    }
    (text, gaps)
}

#[test]
fn typing_the_suggested_letter_does_not_call_the_model() {
    let _g = lock();
    let mut m = load_qwen();
    let h = raw_head(&m);
    let mut session = Session::default();
    let typed = "Thank you for your message. I will reply tomor";
    let Key::Suggested(s) = session.key(&mut m.suggest, &h, typed).unwrap() else { panic!("first key must call the model") };
    let next = s.text.chars().next().expect("non-empty suggestion");
    let cached = m.suggest.cached_tokens().to_vec();
    let typed2 = format!("{typed}{next}");
    match session.key(&mut m.suggest, &h, &typed2).unwrap() {
        Key::Skipped(rest) => assert_eq!(rest, s.text[next.len_utf8()..]),
        Key::Suggested(_) => panic!("model was called for the suggested letter"),
    }
    assert_eq!((session.model_calls, session.skipped), (1, 1));
    assert_eq!(m.suggest.cached_tokens(), &cached[..], "model memory changed");
    // a different letter calls the model again
    let other = if next == 'x' { 'y' } else { 'x' };
    assert!(matches!(session.key(&mut m.suggest, &h, &format!("{typed}{other}")).unwrap(), Key::Suggested(_)));
    assert_eq!(session.model_calls, 2);
}

const REWRITE_INSTRUCTION: &str = "Rewrite the text below: fix mistakes, improve the wording, keep the meaning and the language. Reply with the rewritten text only.";
const REWRITE_TEXT: &str = "Hi Anna, i wanted to tell you that the report are almost ready, we has finished the most part of it yesterday \
and only the summary left. I think we can sent it to the client on friday if nobody have objections. Also the numbers in \
the second table was checked again by Mark and they looks correct now. Let me know if you wants to read it before.";

fn run_rewrite(m: &mut Loaded, job: &mut RewriteJob) -> String {
    let mut text = String::new();
    loop {
        match job.step(&mut m.rewrite).unwrap() {
            Step::Prompt => {}
            Step::Text(t) => text.push_str(&t),
            Step::Finished(t) | Step::Bound(t) => {
                text.push_str(&t);
                return text;
            }
        }
    }
}

#[test]
fn suggestion_during_rewrite_matches_and_keeps_cache_and_cancel_stops_at_a_portion() {
    let _g = lock();
    let mut busy = load_qwen();
    let mut plain = load_qwen();
    let h = raw_head(&busy);
    let prompt = model::rewrite_prompt(&busy.rewrite, REWRITE_INSTRUCTION, REWRITE_TEXT).unwrap();
    assert!(prompt.len() > 3 * 32, "the prompt must take several portions: {}", prompt.len());
    let mut job = RewriteJob::new(&busy.rewrite, prompt.clone(), 32, 40).unwrap();
    let steps = ["Hello Anna, I wanted to", "Hello Anna, I wanted to ask whether", "Hello Anna, I wanted to ask whether the rep", "Hello Anna, I wanted to ask whether the report"];
    let mut streamed = String::new();
    for s in steps {
        for _ in 0..2 {
            if let Step::Text(t) | Step::Finished(t) | Step::Bound(t) = job.step(&mut busy.rewrite).unwrap() {
                streamed.push_str(&t);
            }
        }
        let (a, b) = (plain.suggest.suggest(&h, s, true).unwrap(), busy.suggest.suggest(&h, s, true).unwrap());
        assert_eq!(a.text, b.text, "typed {s:?}");
        assert_eq!((a.sync.reused, a.sync.decoded), (b.sync.reused, b.sync.decoded), "typed {s:?}");
    }
    let range = busy.suggest.memory_range(0);
    streamed.push_str(&run_rewrite(&mut busy, &mut job));
    assert!(!streamed.trim().is_empty());
    assert_eq!(streamed, job.text());
    assert_eq!(busy.suggest.memory_range(0), range, "the Rewrite touched the suggestion's memory");
    let next = "Hello Anna, I wanted to ask whether the report is";
    let (a, b) = (plain.suggest.suggest(&h, next, true).unwrap(), busy.suggest.suggest(&h, next, true).unwrap());
    assert_eq!(a.text, b.text);
    assert!(b.sync.reused > 0 && b.sync.decoded <= 3, "suggestion recomputed its text after the Rewrite: {:?}", b.sync);

    // cancel in the middle of the prompt: nothing more is computed, the Rewrite memory is free
    let mut cancelled = RewriteJob::new(&busy.rewrite, prompt.clone(), 32, 40).unwrap();
    assert_eq!(cancelled.step(&mut busy.rewrite).unwrap(), Step::Prompt);
    assert!(busy.rewrite.memory_range(0).1 >= 31, "one portion was read");
    cancelled.cancel(&mut busy.rewrite);
    assert_eq!(busy.rewrite.memory_range(0).1, -1, "cancel released the Rewrite memory");
    assert!(cancelled.is_finished());
    assert_eq!(cancelled.step(&mut busy.rewrite).unwrap(), Step::Finished(String::new()));
    assert_eq!(busy.rewrite.memory_range(0).1, -1, "a cancelled Rewrite computes nothing more");
    // the next Rewrite works and gives the same text as the first one
    let mut again = RewriteJob::new(&busy.rewrite, prompt, 32, 40).unwrap();
    assert_eq!(run_rewrite(&mut busy, &mut again), streamed);
}

#[test]
fn one_bundle_per_process() {
    let _g = lock();
    api();
    let err = ffi::bundle(&lib_dir().with_file_name("vulkan"), None, Some(quiet)).err().expect("a second bundle is refused");
    assert!(err.contains("one llama.cpp bundle per process"), "{err}");
    assert!(ffi::bundle(&lib_dir(), None, Some(quiet)).is_ok(), "the same bundle again is fine");
}

#[test]
fn devices_mode_lists_the_processor() {
    let _g = lock();
    let out = Command::new(env!("CARGO_BIN_EXE_writepilot-engine")).arg("devices").arg("--lib").arg(lib_dir()).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("JSON on stdout");
    let devs = v["devices"].as_array().unwrap();
    assert!(devs.iter().any(|d| d["type"] == "cpu" && d["total_bytes"].as_u64().unwrap() > 0), "{v}");
    // a missing directory: a JSON error, not a crash
    let out = Command::new(env!("CARGO_BIN_EXE_writepilot-engine")).args(["devices", "--lib", r"C:\no\such\dir"]).output().unwrap();
    assert!(!out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("JSON on stdout");
    assert!(v["error"].as_str().is_some_and(|e| e.contains(r"C:\no\such\dir")), "the error names the directory: {v}");
}

// ---------------------------------------------------------------------------------------------------------------
// Through the worker process

fn client_config(exe: PathBuf) -> ClientConfig {
    let launch = Launch { accelerator: Accelerator::Cpu, lib: lib_dir(), cudart: None, device: "cpu".into(), vram: None };
    let mut cfg = ClientConfig::new(exe, qwen(), PromptFormat::Raw, vec![launch]);
    cfg.threads = THREADS;
    cfg.ctx = CTX;
    cfg.batch = BATCH;
    cfg
}

fn start_client() -> Client {
    Client::start(client_config(PathBuf::from(env!("CARGO_BIN_EXE_writepilot-engine")))).unwrap()
}

/// Reads the client's events and keeps all of them for checks at the end.
struct Events<'a> {
    client: &'a Client,
    seen: Vec<Event>,
}

impl<'a> Events<'a> {
    fn new(client: &'a Client) -> Self {
        Events { client, seen: Vec::new() }
    }

    fn wait(&mut self, what: &str, timeout: Duration, pred: impl Fn(&Event) -> bool) -> Event {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.client.events().recv_timeout(left) {
                Ok(e) => {
                    self.seen.push(e.clone());
                    if let Event::State(EngineState::Stopped { reason }) = &e {
                        if !what.contains("stop") {
                            panic!("engine stopped while waiting for {what}: {reason}");
                        }
                    }
                    if pred(&e) {
                        return e;
                    }
                }
                Err(_) => panic!("no {what} within {} ms; events: {:?}", timeout.as_millis(), self.seen),
            }
        }
    }

    fn ready(&mut self) -> (u64, u32) {
        match self.wait("ready", Duration::from_secs(60), |e| matches!(e, Event::State(EngineState::Ready { .. }))) {
            Event::State(EngineState::Ready { generation, pid, .. }) => (generation, pid),
            _ => unreachable!(),
        }
    }

    fn finished(&mut self, id: u64) -> Outcome {
        match self.wait(&format!("end of request {id}"), Duration::from_secs(60), |e| matches!(e, Event::Finished { id: i, .. } if *i == id)) {
            Event::Finished { outcome, .. } => outcome,
            _ => unreachable!(),
        }
    }

    fn done_text(&mut self, id: u64) -> String {
        match self.finished(id) {
            Outcome::Done { text } => text,
            o => panic!("request {id} ended with {o:?}"),
        }
    }

    fn endings(&self) -> HashMap<u64, Vec<Outcome>> {
        let mut m: HashMap<u64, Vec<Outcome>> = HashMap::new();
        for e in &self.seen {
            if let Event::Finished { id, outcome } = e {
                m.entry(*id).or_default().push(outcome.clone());
            }
        }
        m
    }
}

fn kill_pid(pid: u32) {
    // SAFETY: test code; the handle is closed after use.
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, false, pid).expect("open worker process");
        TerminateProcess(h, 9).expect("terminate worker");
        let _ = CloseHandle(h);
    }
}

/// Suspends every thread of the process from outside, the way a driver hang would look to the client.
fn suspend_process(pid: u32) -> usize {
    let mut n = 0;
    // SAFETY: test code; snapshot and thread handles are closed after use.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0).expect("thread snapshot");
        let mut te = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let mut more = Thread32First(snap, &mut te).is_ok();
        while more {
            if te.th32OwnerProcessID == pid {
                if let Ok(t) = OpenThread(THREAD_SUSPEND_RESUME, false, te.th32ThreadID) {
                    if SuspendThread(t) != u32::MAX {
                        n += 1;
                    }
                    let _ = CloseHandle(t);
                }
            }
            more = Thread32Next(snap, &mut te).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    n
}

fn open_for_wait(pid: u32) -> HANDLE {
    // SAFETY: test code; the caller closes the handle.
    unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid).expect("open process") }
}

fn exited_within(h: HANDLE, timeout: Duration) -> bool {
    // SAFETY: valid process handle opened with SYNCHRONIZE; closed here.
    unsafe {
        let r = WaitForSingleObject(h, timeout.as_millis() as u32);
        let _ = CloseHandle(h);
        r == WAIT_OBJECT_0
    }
}

#[test]
fn worker_suggestion_and_alternatives_match_in_process() {
    let _g = lock();
    let c = start_client();
    let mut ev = Events::new(&c);
    ev.ready();
    let mut local = load_qwen();
    let h = raw_head(&local);
    for typed in ["Thank you for your message. I will reply tomor", "Thank you for your message. I will reply tomorrow mor", "Добрый день! Спасибо за ваше пись"] {
        let id = c.text(typed);
        let text = ev.done_text(id);
        let mine = local.suggest.suggest(&h, typed, true).unwrap();
        assert_eq!(text, mine.text, "typed {typed:?}");
        assert!(!text.is_empty());
        assert!(ev.seen.iter().any(|e| matches!(e, Event::Word { id: i, .. } if *i == id)), "words are streamed before done");
    }
    let id = c.alternatives("", "Добрый день,", 5);
    let words = match ev.wait("alternatives", Duration::from_secs(30), |e| matches!(e, Event::Alternatives { id: i, .. } if *i == id)) {
        Event::Alternatives { words, .. } => words,
        _ => unreachable!(),
    };
    assert_eq!(ev.finished(id), Outcome::Done { text: String::new() });
    let mine: Vec<Alternative> = local.suggest.alternatives(&h, "", "Добрый день,", 5, &mut || {}).unwrap();
    assert_eq!(words.iter().map(|w| &w.word).collect::<Vec<_>>(), mine.iter().map(|w| &w.word).collect::<Vec<_>>());
    assert_eq!(words.len(), 5);
}

#[test]
fn killed_worker_is_restarted_and_text_calls_never_block() {
    let _g = lock();
    let c = start_client();
    let mut ev = Events::new(&c);
    let (generation, pid) = ev.ready();
    assert_eq!(generation, 1);
    let first = c.text("Thank you for your message. I will reply tomor");
    ev.wait("first word", Duration::from_secs(30), |e| matches!(e, Event::Word { id, .. } if *id == first));
    kill_pid(pid);
    let base = "Thank you for your message. I will reply tomorrow morning and";
    let mut ids = vec![first];
    let mut slowest = Duration::ZERO;
    let mut call = |typed: &str, ids: &mut Vec<u64>| {
        let t = Instant::now();
        ids.push(c.text(typed));
        slowest = slowest.max(t.elapsed());
    };
    for i in 0..10 {
        call(&base[..base.len() - 10 + i], &mut ids);
    }
    ev.wait("restart", Duration::from_secs(10), |e| matches!(e, Event::State(EngineState::Restarting { .. })));
    for i in 0..10 {
        call(&format!("{base} se{}", &"ndthereport"[..i]), &mut ids);
    }
    let last_typed = format!("{base} se{}", &"ndthereport"[..9]);
    assert!(slowest < Duration::from_millis(5), "a text call took {slowest:?} while the worker was dead or restarting");
    let (generation2, pid2) = ev.ready();
    assert_eq!(generation2, 2);
    assert_ne!(pid2, pid);
    let last = *ids.last().unwrap();
    let text = ev.done_text(last);
    assert_eq!(c.status().sent_in_generation, 1, "after ready exactly one request went out");
    assert_eq!(c.status().restarts, 1);
    let endings = ev.endings();
    for id in &ids {
        assert_eq!(endings.get(id).map(Vec::len), Some(1), "request {id}: {:?}", endings.get(id));
    }
    for id in &ids[1..ids.len() - 1] {
        assert_eq!(endings[id][0], Outcome::Superseded, "request {id}");
    }
    let mut local = load_qwen();
    let h = raw_head(&local);
    assert_eq!(text, local.suggest.suggest(&h, &last_typed, true).unwrap().text);
    // and the next suggestion works as usual
    let id = c.text("Thank you for your message. I will reply tomor");
    assert_eq!(ev.done_text(id), local.suggest.suggest(&h, "Thank you for your message. I will reply tomor", true).unwrap().text);
}

#[test]
fn hung_worker_is_detected_by_silence_and_restarted() {
    let _g = lock();
    let c = start_client();
    let mut ev = Events::new(&c);
    let (_, pid) = ev.ready();
    let threshold = c.status().hang_threshold;
    assert!(suspend_process(pid) > 0, "no thread of the worker suspended");
    let t = Instant::now();
    let typed = "Hello Anna, I wanted to ask whether the rep";
    let id = c.text(typed);
    match ev.wait("restart after hang", Duration::from_secs(30), |e| matches!(e, Event::State(EngineState::Restarting { .. }))) {
        Event::State(EngineState::Restarting { reason, .. }) => assert!(reason.contains("hung"), "{reason}"),
        _ => unreachable!(),
    }
    let found = t.elapsed();
    assert!(found >= threshold && found < threshold + Duration::from_secs(1), "hang found after {found:?}, threshold {threshold:?}");
    let (generation, _) = ev.ready();
    assert_eq!(generation, 2);
    let text = ev.done_text(id);
    let mut local = load_qwen();
    let h = raw_head(&local);
    assert_eq!(text, local.suggest.suggest(&h, typed, true).unwrap().text);
}

#[test]
fn fast_text_changes_cause_no_restart_and_every_request_ends() {
    let _g = lock();
    let c = start_client();
    let mut ev = Events::new(&c);
    ev.ready();
    let sentence = "Thank you for your message, I will look at the report tomorrow morning and send you my comments before lunch so that we can discuss them";
    let chars: Vec<(usize, char)> = sentence.char_indices().collect();
    let mut ids = Vec::new();
    for i in 0..200 {
        let (at, ch) = chars[i % chars.len()];
        ids.push(c.text(&sentence[..at + ch.len_utf8()]));
        if i % 10 == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    let last = *ids.last().unwrap();
    ev.done_text(last);
    let deadline = Instant::now() + Duration::from_secs(10);
    while ev.endings().len() < ids.len() && Instant::now() < deadline {
        if let Ok(e) = c.events().recv_timeout(Duration::from_millis(100)) {
            ev.seen.push(e);
        }
    }
    let endings = ev.endings();
    for id in &ids {
        assert_eq!(endings.get(id).map(Vec::len), Some(1), "request {id}: {:?}", endings.get(id));
    }
    assert!(!ev.seen.iter().any(|e| matches!(e, Event::State(EngineState::Restarting { .. }))), "a restart happened");
    assert_eq!(c.status().restarts, 0);
    assert_eq!(c.status().generation, 1);
}

#[test]
fn rewrite_through_worker_lets_suggestions_pass_and_cancels() {
    let _g = lock();
    let c = start_client();
    let mut ev = Events::new(&c);
    ev.ready();
    let portion = match c.status().state {
        EngineState::Ready { info, .. } => info.portion_tokens as usize,
        s => panic!("{s:?}"),
    };
    assert!((1..=32).contains(&portion), "processor portion {portion}");
    let mut local = load_qwen();
    let h = raw_head(&local);

    let rid = c.rewrite(REWRITE_INSTRUCTION, REWRITE_TEXT, 60);
    ev.wait("first Rewrite token", Duration::from_secs(30), |e| matches!(e, Event::Token { id, .. } if *id == rid));
    let typed = "Hello Anna, I wanted to ask whether the rep";
    let tid = c.text(typed);
    let text = ev.done_text(tid);
    assert!(
        !ev.seen.iter().any(|e| matches!(e, Event::Finished { id, .. } if *id == rid)),
        "the suggestion waited for the whole Rewrite instead of passing between its portions"
    );
    assert_eq!(text, local.suggest.suggest(&h, typed, true).unwrap().text);
    // 60 tokens do not hold the whole variant: the worker refuses it instead of reporting it done
    let cut = Outcome::Error(writepilot_core::portion::VARIANT_CUT.into());
    assert_eq!(ev.finished(rid), cut);
    let streamed_of = |ev: &Events, rid: u64| -> String {
        ev.seen.iter().filter_map(|e| match e { Event::Token { id, text } if *id == rid => Some(text.as_str()), _ => None }).collect()
    };
    let first = streamed_of(&ev, rid);
    let mut job = RewriteJob::new(&local.rewrite, model::rewrite_prompt(&local.rewrite, REWRITE_INSTRUCTION, REWRITE_TEXT).unwrap(), portion, 60).unwrap();
    assert_eq!(first, run_rewrite(&mut local, &mut job), "the worker's Rewrite equals the one in this process");
    assert_eq!(job.tokens(), 60, "it stopped at the bound");

    // cancel a long Rewrite after its first token
    let long = format!("{REWRITE_TEXT} {REWRITE_TEXT} {REWRITE_TEXT}");
    let cid = c.rewrite(REWRITE_INSTRUCTION, &long, 400);
    ev.wait("first token of the long Rewrite", Duration::from_secs(60), |e| matches!(e, Event::Token { id, .. } if *id == cid));
    let mark = ev.seen.len();
    let t = Instant::now();
    c.cancel(cid);
    assert_eq!(ev.finished(cid), Outcome::Cancelled);
    let took = t.elapsed();
    let late = ev.seen[mark..].iter().filter(|e| matches!(e, Event::Token { id, .. } if *id == cid)).count();
    assert!(took < Duration::from_millis(500), "cancel took {took:?}");
    assert!(late <= 3, "{late} tokens after the cancel: it did not stop at the next portion");

    // the next Rewrite works
    let again = c.rewrite(REWRITE_INSTRUCTION, REWRITE_TEXT, 60);
    assert_eq!(ev.finished(again), cut);
    assert_eq!(streamed_of(&ev, again), first);
}

#[test]
fn protocol_version_mismatch_is_refused() {
    let _g = lock();
    let fake = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("examples").join("old_protocol_worker.exe");
    assert!(fake.exists(), "{} not built (cargo test builds examples)", fake.display());
    let c = Client::start(client_config(fake)).unwrap();
    let mut ev = Events::new(&c);
    let reason = match ev.wait("stop on version mismatch", Duration::from_secs(20), |e| matches!(e, Event::State(EngineState::Stopped { .. }))) {
        Event::State(EngineState::Stopped { reason }) => reason,
        _ => unreachable!(),
    };
    assert!(reason.contains("protocol version") && reason.contains("another version of WritePilot"), "{reason}");
    let id = c.text("abc");
    assert!(matches!(ev.finished(id), Outcome::Error(e) if e.contains("protocol version")));
    assert_eq!(c.status().restarts, 0, "a mismatching worker is not restarted");
}

#[test]
fn client_death_terminates_the_worker() {
    let _g = lock();
    let holder = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("examples").join("client_holder.exe");
    assert!(holder.exists(), "{} not built (cargo test builds examples)", holder.display());
    let mut child = Command::new(&holder)
        .arg(env!("CARGO_BIN_EXE_writepilot-engine"))
        .arg(lib_dir())
        .arg(qwen())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let pid: u32 = line.trim().strip_prefix("worker ").and_then(|p| p.parse().ok()).unwrap_or_else(|| panic!("holder said {line:?}"));
    let worker = open_for_wait(pid);
    assert!(!exited_within(open_for_wait(pid), Duration::from_millis(200)), "worker is running");
    // a hung worker does not notice the end of its channel: only the job object can end it
    assert!(suspend_process(pid) > 0);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(exited_within(worker, Duration::from_secs(10)), "the worker outlived its client");
}

/// The first process whose parent is `parent`, waited for up to `limit`.
fn child_of(parent: u32, limit: Duration) -> Option<u32> {
    let start = Instant::now();
    while start.elapsed() < limit {
        // SAFETY: test code; the snapshot handle is closed after use.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).expect("process snapshot");
            let mut pe = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut more = Process32FirstW(snap, &mut pe).is_ok();
            let mut found = None;
            while more && found.is_none() {
                if pe.th32ParentProcessID == parent && pe.th32ProcessID != parent {
                    found = Some(pe.th32ProcessID);
                }
                more = Process32NextW(snap, &mut pe).is_ok();
            }
            let _ = CloseHandle(snap);
            if found.is_some() {
                return found;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

#[test]
fn death_of_the_starter_terminates_a_running_bundle_probe() {
    // A bundle probe (`writepilot-engine devices`) runs at every start of the program and, with a hung driver, up to
    // its time limit or for ever: when the program ends meanwhile (Quit, a kill, a crash), the probe must end with it.
    let holder = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("examples").join("probe_holder.exe");
    assert!(holder.exists(), "{} not built (cargo test builds examples)", holder.display());
    let mut child = Command::new(&holder).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let probe = child_of(child.id(), Duration::from_secs(20)).expect("the holder starts its probe");
    let probe_handle = open_for_wait(probe);
    assert!(!exited_within(open_for_wait(probe), Duration::from_millis(300)), "the probe is running");
    child.kill().unwrap();
    child.wait().unwrap();
    let gone = exited_within(probe_handle, Duration::from_secs(10));
    if !gone {
        // SAFETY: test code; the orphan is ended so that a failing run leaves nothing behind.
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, probe) {
                let _ = TerminateProcess(h, 1);
                let _ = CloseHandle(h);
            }
        }
    }
    assert!(gone, "the bundle probe outlived the process that started it");
}

#[test]
fn text_longer_than_the_context_is_cut_from_the_start_in_large_steps() {
    let _g = lock();
    let mut m = load_qwen();
    let h = raw_head(&m);
    let sentence = "The quarterly report covers sales, costs and the plans of every regional office for the next year. ";
    let mut typed = sentence.repeat(150);
    let tokens = m.suggest.tokenize(&typed, false, false).len();
    assert!(tokens > 2 * CTX as usize, "the text must be longer than the context: {tokens} tokens");
    let first = m.suggest.suggest(&h, &typed, true).expect("a suggestion despite the length");
    assert!(first.sync.decoded > CTX as usize / 2, "{:?}", first.sync);
    // Twelve more words: the cut stays put for a quarter of the context, so at most one key reads the text again.
    let mut full_reads = 0;
    for w in ["We", "expect", "the", "northern", "office", "to", "grow", "faster", "than", "the", "others", "next"] {
        typed.push_str(w);
        typed.push(' ');
        let s = m.suggest.suggest(&h, &typed, true).unwrap();
        if s.sync.decoded > 64 {
            full_reads += 1;
        }
    }
    assert!(full_reads <= 1, "the cut moved on {full_reads} keys");
    // Alternatives at the end of the long text count room for every branch.
    let alts = m.suggest.alternatives(&h, "", &typed, 3, &mut || {}).unwrap();
    assert_eq!(alts.len(), 3);
    // With a stable start the long text is cut, never the start: the prompt is the suggestion's own, so the
    // suggestion asked for next reads nothing but what the alternatives' smaller window had cut off.
    let stable = "I am a doctor who writes short and polite replies.\n\n";
    let prompt = m.suggest.suggestion_prompt(&h, stable, &typed, 3 * writepilot_core::text::MAX_TOKENS).unwrap();
    let lead = m.suggest.suggestion_prompt(&h, stable, "", 3 * writepilot_core::text::MAX_TOKENS).unwrap();
    assert_eq!(&prompt[..lead.len()], &lead[..], "the stable start is whole in the alternatives' prompt");
    let alts = m.suggest.alternatives(&h, stable, &typed, 3, &mut || {}).unwrap();
    assert_eq!(alts.len(), 3);
}

#[test]
fn rewrite_with_a_limit_of_zero_tokens_produces_nothing() {
    let _g = lock();
    let mut m = load_qwen();
    let prompt = model::rewrite_prompt(&m.rewrite, REWRITE_INSTRUCTION, REWRITE_TEXT).unwrap();
    let mut job = RewriteJob::new(&m.rewrite, prompt, 32, 0).unwrap();
    assert_eq!(job.step(&mut m.rewrite).unwrap(), Step::Finished(String::new()));
    assert_eq!((job.tokens(), job.text(), job.is_finished()), (0, "", true));
    assert_eq!(m.rewrite.memory_range(0).1, -1, "nothing was computed");
}
