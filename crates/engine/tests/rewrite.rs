//! Rewrite on a real small model: the request of `core::rewrite::build`, the reply cleaned by
//! `core::rewrite::reply::Reply`, the bound of `core::rewrite::output_tokens`. Gemma 3 1B is the model of the UI test run
//! that repeated its JSON object for 30 s; Qwen3 0.6B is the test model of the other engine tests. CPU build of
//! llama.cpp b12110, as in tests/engine.rs; paths can be overridden with WRITEPILOT_LLAMA_DIR, WRITEPILOT_GEMMA3_MODEL
//! and WRITEPILOT_TEST_MODEL. A missing file fails the test with its name.

use std::ffi::{c_char, c_void};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use writepilot_core::rewrite::reply::Reply;
use writepilot_core::rewrite::{Action, RewriteContext, build, estimate_tokens};
use writepilot_engine::ffi::{self, Api};
use writepilot_engine::model::{self, Loaded, ModelOptions, RewriteJob, Step};

static LOCK: Mutex<()> = Mutex::new(());

/// The Rewrite window waits for its variant at most this long (the UI test run gave up after 30 s).
const DONE_WITHIN: Duration = Duration::from_secs(30);

const ENGLISH: &str = "hi team, i wanted to tell you that the report are almost ready and we will sent it on friday";
const RUSSIAN: &str = "привет, хотел сказать что отчет почти готов и мы отправим его в пятницу";

fn path(var: &str, default: &str) -> PathBuf {
    let p = std::path::absolute(std::env::var(var).unwrap_or_else(|_| default.to_string())).unwrap();
    assert!(p.exists(), "required file missing: {} (set {var})", p.display());
    p
}

unsafe extern "C" fn quiet(_level: i32, _text: *const c_char, _user: *mut c_void) {}

fn api() -> &'static Api {
    let lib = path("WRITEPILOT_LLAMA_DIR", concat!(env!("CARGO_MANIFEST_DIR"), r"\..\..\..\writepilot-data\llama\b12110\cpu"));
    ffi::bundle(&lib, None, Some(quiet)).expect("llama.dll of b12110 loads")
}

fn load(model_path: PathBuf) -> Loaded {
    // the context of the product (ModelOptions::default) with the thread count of the other tests
    let opts = ModelOptions { device: None, n_ctx: 4096, n_batch: 256, n_threads: 4 };
    model::load(api(), &model_path, &opts).expect("model loads")
}

fn gemma3() -> PathBuf {
    path("WRITEPILOT_GEMMA3_MODEL", concat!(env!("CARGO_MANIFEST_DIR"), r"\..\..\..\writepilot-data\models\gemma-3-1b-it-Q4_K_M.gguf"))
}

fn qwen06() -> PathBuf {
    path("WRITEPILOT_TEST_MODEL", concat!(env!("CARGO_MANIFEST_DIR"), r"\..\..\..\writepilot-data\models\Qwen3-0.6B-Q8_0.gguf"))
}

/// How one Rewrite ended.
#[derive(Debug, PartialEq)]
enum End {
    /// The model ended its turn (an end-of-generation token).
    Turn,
    /// The output bound was reached.
    Bound,
    /// The clean reply saw a second variant and the job was cancelled, as the runtime does.
    SecondVariant,
}

struct Run {
    variant: String,
    raw: String,
    tokens: usize,
    bound: u32,
    took: Duration,
    end: End,
}

/// One Rewrite of `source` as the runtime makes it: the request of the product, the job in portions of 32 (the
/// processor), the reply cleaned piece by piece and the job stopped when a second variant starts.
fn rewrite(m: &mut Loaded, source: &str) -> Run {
    let req = build(source, &Action::Improve, &RewriteContext::default()).unwrap();
    let prompt = model::rewrite_prompt(&m.rewrite, &req.instruction, &req.text).unwrap();
    let mut job = RewriteJob::new(&m.rewrite, prompt, 32, req.local_max_tokens as usize).unwrap();
    let mut reply = Reply::new(source);
    let mut shown = String::new();
    let t = Instant::now();
    let end = loop {
        assert!(t.elapsed() < DONE_WITHIN, "no end within {DONE_WITHIN:?}: {:?}", job.text());
        match job.step(&mut m.rewrite).unwrap() {
            Step::Prompt => {}
            Step::Text(piece) => {
                let p = reply.push(&piece);
                shown.push_str(&p.text);
                if p.complete {
                    job.cancel(&mut m.rewrite);
                    break End::SecondVariant;
                }
            }
            Step::Finished(piece) => {
                shown.push_str(&reply.push(&piece).text);
                break End::Turn;
            }
            Step::Bound(piece) => {
                shown.push_str(&reply.push(&piece).text);
                break End::Bound;
            }
        }
    };
    shown.push_str(&reply.finish(Some(job.text())).text);
    assert_eq!(shown, reply.text(), "the pieces shown make up the variant");
    Run { variant: shown, raw: job.text().to_string(), tokens: job.tokens(), bound: req.local_max_tokens, took: t.elapsed(), end }
}

fn check(name: &str, source: &str, run: &Run) {
    eprintln!(
        "{name}: {:?} in {} ms, {} of {} tokens, ended by {:?}; raw reply {:?}",
        run.variant,
        run.took.as_millis(),
        run.tokens,
        run.bound,
        run.end,
        run.raw
    );
    let v = &run.variant;
    assert!(!v.trim().is_empty(), "{name}: empty variant from {:?}", run.raw);
    for bad in ["{", "<text>", "</text>", "source_text"] {
        assert!(!v.contains(bad), "{name}: {bad:?} in the variant {v:?}");
    }
    assert!(run.tokens <= run.bound as usize, "{name}: {} tokens over the bound {}", run.tokens, run.bound);
    assert!(run.took < DONE_WITHIN, "{name}: {:?}", run.took);
    assert_ne!(run.end, End::Bound, "{name}: the bound stopped a variant that should have ended: {:?}", run.raw);
    assert_ne!(v.trim(), source.trim(), "{name}: the text came back unchanged");
    let cyrillic = |s: &str| s.chars().filter(|c| ('а'..='я').contains(&c.to_lowercase().next().unwrap_or(' '))).count();
    if cyrillic(source) > 0 {
        assert!(cyrillic(v) * 2 > v.chars().filter(|c| c.is_alphabetic()).count(), "{name}: the language changed: {v:?}");
    } else {
        assert_eq!(cyrillic(v), 0, "{name}: the language changed: {v:?}");
    }
}

/// The end of the model's turn is an end-of-generation token of the vocabulary, so the job stops on it
/// (`RewriteJob` ends on `Engine::is_eog`); and the estimate of the request is not below the real token count.
fn check_turn_end_and_estimate(m: &Loaded, turn_end: &str) {
    let t = m.rewrite.tokenize(turn_end, false, true);
    assert_eq!(t.len(), 1, "{turn_end} is one special token: {t:?}");
    assert!(m.rewrite.is_eog(t[0]), "{turn_end} ends the generation");
    for s in [ENGLISH, RUSSIAN] {
        let real = m.rewrite.tokenize(s, false, false).len() as u32;
        eprintln!("{turn_end}: {real} tokens, estimate {} for {s:?}", estimate_tokens(s));
        assert!(estimate_tokens(s) >= real, "estimate {} below the real {real} for {s:?}", estimate_tokens(s));
    }
}

#[test]
fn gemma_3_1b_rewrites_english_and_russian_and_ends_its_turn() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut m = load(gemma3());
    assert!(m.rewrite.chat_template().contains("<start_of_turn>"), "the Gemma 3 template");
    check_turn_end_and_estimate(&m, "<end_of_turn>");
    let en = rewrite(&mut m, ENGLISH);
    check("gemma3 en", ENGLISH, &en);
    let ru = rewrite(&mut m, RUSSIAN);
    check("gemma3 ru", RUSSIAN, &ru);
}

#[test]
fn qwen3_06b_rewrites_english_and_russian_and_ends_its_turn() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut m = load(qwen06());
    check_turn_end_and_estimate(&m, "<|im_end|>");
    let en = rewrite(&mut m, ENGLISH);
    check("qwen3 en", ENGLISH, &en);
    let ru = rewrite(&mut m, RUSSIAN);
    check("qwen3 ru", RUSSIAN, &ru);
}
