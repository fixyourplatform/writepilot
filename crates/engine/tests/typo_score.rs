//! Scores of typo candidates on the CPU build of llama.cpp b12110 with Qwen3 0.6B Q8_0, as in
//! `engine.rs` (same paths and overrides). The measurement is `#[ignore]`d and run by hand with the model and device
//! of the measurement.

use std::path::PathBuf;
use std::time::Instant;

use writepilot_core::catalog::PromptFormat;
use writepilot_core::typo::{self, Speller};
use writepilot_engine::ffi;
use writepilot_engine::model::{self, ModelOptions};

fn path(var: &str, default: &str) -> PathBuf {
    let p = std::path::absolute(std::env::var(var).unwrap_or_else(|_| default.to_string())).unwrap();
    assert!(p.exists(), "required file missing: {} (set {var})", p.display());
    p
}

fn words(w: &[&str]) -> Vec<String> {
    w.iter().map(|s| s.to_string()).collect()
}

#[test]
fn the_right_spelling_scores_higher_and_the_suggestion_cache_stays_intact() {
    let api = ffi::bundle(&path("WRITEPILOT_LLAMA_DIR", concat!(env!("CARGO_MANIFEST_DIR"), r"\..\..\..\writepilot-data\llama\b12110\cpu")), None, None).unwrap();
    let opts = ModelOptions { device: None, n_ctx: 1024, n_batch: 256, n_threads: 4 };
    let mut m = model::load(api, &path("WRITEPILOT_TEST_MODEL", concat!(env!("CARGO_MANIFEST_DIR"), r"\..\..\..\writepilot-data\models\Qwen3-0.6B-Q8_0.gguf")), &opts).unwrap();
    let h = model::head(&m.suggest, PromptFormat::Raw, "");
    let w = words(&["automaticly", "automatically", "automatic"]);
    let s = m.suggest.score(&h, "", "Your changes are saved ", &w, &mut || {}).unwrap();
    assert_eq!(s.len(), 3);
    assert!(s.iter().all(|x| x.is_finite() && *x < 0.0), "{s:?}");
    assert!(s[1] > s[0] + typo::MIN_LOGPROB_DELTA, "the right spelling wins: {s:?}");
    assert_eq!(typo::choose(&s, typo::MIN_LOGPROB_DELTA).0, Some(0), "«automatically» is chosen: {s:?}");
    // the same scores again from the reused prompt
    let again = m.suggest.score(&h, "", "Your changes are saved ", &w, &mut || {}).unwrap();
    assert!(s.iter().zip(&again).all(|(a, b)| (a - b).abs() < 1e-3), "{s:?} {again:?}");
    // the branches are gone: a suggestion after scoring is the one without
    let after = m.suggest.suggest(&h, "Your changes are saved", true).unwrap().text;
    m.suggest.reset();
    let fresh = m.suggest.suggest(&h, "Your changes are saved", true).unwrap().text;
    assert_eq!(after, fresh);
    // too many words for the sequences, or an empty one, is an error, not a wrong answer
    assert!(m.suggest.score(&h, "", "a ", &words(&["a", "b", "c", "d", "e", "f"]), &mut || {}).is_err());
    assert!(m.suggest.score(&h, "", "a ", &words(&["a", ""]), &mut || {}).is_err());
}

fn median_spread(mut v: Vec<f64>) -> (f64, f64, f64) {
    v.sort_by(f64::total_cmp);
    (v[v.len() / 2], v[0], v[v.len() - 1])
}

/// The measurement of typo scores on a chosen model and device, for example:
/// `set WRITEPILOT_SCORE_LIB=%CD%\..\writepilot-data\llama\b12110\cuda-13.4` from the repository root (a relative
/// value resolves against `crates/engine`, the test's working directory) (`WRITEPILOT_SCORE_CUDART`,
/// `WRITEPILOT_SCORE_MODEL`, `WRITEPILOT_SCORE_DEVICE=CUDA0`) and
/// `cargo test --release -p writepilot-engine --test typo_score -- --ignored --nocapture measurement`.
#[test]
#[ignore = "measurement, run by hand"]
fn measurement() {
    let lib = path("WRITEPILOT_SCORE_LIB", concat!(env!("CARGO_MANIFEST_DIR"), r"\..\..\..\writepilot-data\llama\b12110\cpu"));
    let cudart = std::env::var("WRITEPILOT_SCORE_CUDART").ok().map(PathBuf::from);
    let api = ffi::bundle(&lib, cudart.as_deref(), None).unwrap();
    let device = model::device_index(api, &std::env::var("WRITEPILOT_SCORE_DEVICE").unwrap_or_else(|_| "cpu".into())).unwrap();
    let file = path("WRITEPILOT_SCORE_MODEL", concat!(env!("CARGO_MANIFEST_DIR"), r"\..\..\..\writepilot-data\models\Qwen3-0.6B-Q8_0.gguf"));
    let opts = ModelOptions { device, n_ctx: 4096, n_batch: 512, n_threads: 4 };
    let mut m = model::load(api, &file, &opts).unwrap();
    let name = file.file_name().unwrap().to_string_lossy().into_owned();
    let h = model::head(&m.suggest, PromptFormat::Turn, &name);
    let speller = Speller::builtin();
    println!("model {name}, device {:?}", device);

    // (context, typed word, the right word or "" for a word typed on purpose)
    let mut cases: Vec<(&str, &str, &str)> = vec![
        ("Don't worry, your changes are saved ", "automaticly", "automatically"),
        ("It is ", "basicly", "basically"),
        ("I asked them ", "specificly", "specifically"),
        ("Prices went up ", "dramaticly", "dramatically"),
        ("The company announced it ", "publically", "publicly"),
        ("Let's meet ", "tommorow", "tomorrow"),
        ("I would ", "reccomend", "recommend"),
        ("Is it really ", "neccessary", "necessary"),
        ("At the turn of the ", "milenium", "millennium"),
        ("I was so ", "embarased", "embarrassed"),
        ("The hotel can ", "acommodate", "accommodate"),
        ("We care about the ", "enviromnent", "environment"),
        ("Thanks for the ", "updte", "update"),
        ("Привет! Как у тебя ", "дила", "дела"),
        ("Спасибо, ", "пожалуста", "пожалуйста"),
        ("Я буду ", "сечас", "сейчас"),
        ("Оставьте ", "коментарий", "комментарий"),
        ("Нужно ", "расчитать", "рассчитать"),
        ("Добрый день, ", "приветсвую", "приветствую"),
        ("Я не могу это ", "чуствовать", "чувствовать"),
        ("Встретимся ", "сегоня", "сегодня"),
    ];
    let legit = [
        "gonna", "wanna", "kinda", "lol", "btw", "repo", "repos", "config", "async", "localhost", "webhook", "frontend",
        "backend", "kubectl", "qwen", "llama", "cuda", "vulkan", "tauri", "rustc", "github", "npm", "dedupe", "okay",
        "ok", "selfie", "emoji", "blockchain", "podcast", "covid", "zoomer", "vibe", "lowkey", "writepilot", "nginx",
        "lisbon", "ingvar", "brynja", "tamsin",
    ];
    for w in legit {
        cases.push(("I pushed the fix and wrote to the team about ", w, ""));
    }
    for w in ["норм", "кринж", "спс", "имхо", "ютуб", "гугл", "чатик", "ладненько"] {
        cases.push(("Короче, всё ", w, ""));
    }

    let (mut right, mut wrong, mut none, mut false_fix, mut legit_asked, mut typos) = (0, 0, 0, 0, 0, 0);
    let mut jobs = Vec::new();
    for &(ctx, typed, want) in &cases {
        let Some(t) = speller.check(&format!("{ctx}{typed} "), "") else {
            println!("{typed:>12}: not suspected");
            continue;
        };
        if t.candidates.is_empty() {
            println!("{typed:>12}: no candidates (dictionary fix {:?})", t.fix);
            if !want.is_empty() {
                typos += 1;
                none += 1;
            }
            continue;
        }
        let mut w = vec![t.word.clone()];
        w.extend(t.candidates.iter().take(typo::MAX_SCORED - 1).cloned());
        let s = m.suggest.score(&h, "", ctx, &w, &mut || {}).unwrap();
        let (best, _) = typo::choose(&s, typo::MIN_LOGPROB_DELTA);
        let chosen = best.map(|i| w[i + 1].clone());
        let deltas: Vec<String> = w.iter().zip(&s).skip(1).map(|(c, x)| format!("{c} {:+.1}", x - s[0])).collect();
        println!("{typed:>12} -> {:<14} want {want:<13} dict {:?} | {}", chosen.clone().unwrap_or("-".into()), t.fix, deltas.join(", "));
        if want.is_empty() {
            legit_asked += 1;
            false_fix += usize::from(chosen.is_some());
        } else {
            typos += 1;
            match chosen.as_deref() {
                Some(c) if c == want => right += 1,
                Some(_) => wrong += 1,
                None => none += 1,
            }
            jobs.push((ctx, w));
        }
    }
    println!("typos {typos}: right {right}, wrong {wrong}, no fix {none}");
    println!("intended words with candidates {legit_asked}: false fixes {false_fix}");

    // latency: each round goes through all typos (interleaved), the prompt read as after a suggestion of that text
    let (mut warm, mut cold, mut sug_plain, mut sug_after) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for _round in 0..7 {
        for (ctx, w) in &jobs {
            let typed = format!("{ctx}{}", w[0]);
            m.suggest.reset();
            let t = Instant::now();
            m.suggest.score(&h, "", ctx, w, &mut || {}).unwrap();
            cold.push(t.elapsed().as_secs_f64() * 1000.0);
            m.suggest.suggest_with(&h, "", ctx, 6, true, &mut |_| true, &mut || {}).unwrap();
            let t = Instant::now();
            m.suggest.score(&h, "", ctx, w, &mut || {}).unwrap();
            warm.push(t.elapsed().as_secs_f64() * 1000.0);
            // a suggestion of the typed text right after a score, against one right after a suggestion (A, B, A, B)
            let t = Instant::now();
            m.suggest.suggest_with(&h, "", &typed, 6, true, &mut |_| true, &mut || {}).unwrap();
            sug_after.push(t.elapsed().as_secs_f64() * 1000.0);
            m.suggest.suggest_with(&h, "", ctx, 6, true, &mut |_| true, &mut || {}).unwrap();
            let t = Instant::now();
            m.suggest.suggest_with(&h, "", &typed, 6, true, &mut |_| true, &mut || {}).unwrap();
            sug_plain.push(t.elapsed().as_secs_f64() * 1000.0);
        }
    }
    for (label, v) in [("score, prompt read from the start", cold), ("score after a suggestion of the text before the word", warm), ("suggestion after a suggestion", sug_plain), ("suggestion after a score", sug_after)] {
        let n = v.len();
        let (med, lo, hi) = median_spread(v);
        println!("{label}: median {med:.1} ms, min {lo:.1}, max {hi:.1} (n={n})");
    }
}
