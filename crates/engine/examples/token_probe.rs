//! Which tokens are admissible and which are chosen while a suggestion reproduces the rolled-back tail of the typed
//! text and right after it, measured on the model in this process through the engine's own functions. Not part of the
//! delivery.
//!
//! token_probe --lib DIR --model FILE --cases FILE --out FILE [--top K]
//!
//! `--cases` is the fixture format of `suggestion_check` (`{"cases":[{"name","typed","max_words",…}]}`; other fields
//! are ignored); the per-field context is empty and the prompt is the turn format, built by [`model::head`] as the
//! worker builds it. For every case:
//! - `production`: [`model::Engine::suggest_with`] without reuse; `replayed`: the same loop step by step through the
//!   open functions (`split_tail`, `suggestion_prompt`, `sync`, `prompt_logits` / `logits(-1)`, `text::pick`, `push`,
//!   `shown_part`, `scan_words_max`); `match` says whether both give the same text;
//! - `steps`: every step while the tail is not reproduced and three steps after it: the rest of the tail, the chosen
//!   token, the K best non-markup tokens (`top`), while the tail is pending the K best tokens covering the whole rest
//!   (`cover`) and covering part of it (`part`), and probability sums by the class of the first visible character
//!   (`classes`: all non-markup tokens; `cover_classes`: covering tokens by what they write past the tail);
//! - `forced` (a tail of white space only): after the same prompt the tokens the tokenizer writes the tail with, then
//!   the K best tokens of the free step, the class sums and the greedy continuation.
//!
//! Log-probabilities are logit − `text::log_sum_exp` over the whole vocabulary. Pieces are escaped: `\t`, `\n`, `\r`,
//! `\\`, other control characters as `\u{…}`, bytes that are not UTF-8 as `\xNN`.

use std::collections::BTreeMap;
use std::ffi::{c_char, c_void};
use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};
use writepilot_core::catalog::PromptFormat;
use writepilot_core::text::{self, scan_words_max, shown_part, split_tail};
use writepilot_engine::ffi::{self, Token};
use writepilot_engine::model::{self, Engine, Head, ModelOptions};

#[derive(Deserialize)]
struct Case {
    name: String,
    typed: String,
    max_words: u32,
}

#[derive(Deserialize)]
struct Cases {
    cases: Vec<Case>,
}

unsafe extern "C" fn quiet(_level: i32, _text: *const c_char, _user: *mut c_void) {}

const CLASSES: [&str; 7] = ["cyrillic", "latin", "digit", "space_or_control", "other", "partial_utf8", "empty"];
const CYR: usize = 0;
const LAT: usize = 1;
const DIG: usize = 2;
const SPACE: usize = 3;
const OTHER: usize = 4;
const PARTIAL: usize = 5;
const EMPTY: usize = 6;

fn is_cyrillic(c: char) -> bool {
    ('\u{400}'..='\u{52F}').contains(&c)
}

fn is_latin(c: char) -> bool {
    c.is_ascii_alphabetic() || (('\u{C0}'..='\u{24F}').contains(&c) && c != '\u{D7}' && c != '\u{F7}')
}

/// Class of the first visible character of `p` (index into [`CLASSES`]), and whether `p` is a space followed by a
/// Cyrillic or a Latin letter.
fn classify(p: &[u8]) -> (usize, bool, bool) {
    if p.is_empty() {
        return (EMPTY, false, false);
    }
    let mut main = SPACE;
    'chunks: for chunk in p.utf8_chunks() {
        for c in chunk.valid().chars() {
            if c.is_whitespace() {
                continue;
            }
            main = if c.is_control() {
                SPACE
            } else if is_cyrillic(c) {
                CYR
            } else if is_latin(c) {
                LAT
            } else if c.is_numeric() {
                DIG
            } else {
                OTHER
            };
            break 'chunks;
        }
        if !chunk.invalid().is_empty() {
            main = PARTIAL;
            break;
        }
    }
    let after_space = if p[0] == b' ' { p[1..].utf8_chunks().next().and_then(|c| c.valid().chars().next()) } else { None };
    (main, after_space.is_some_and(is_cyrillic), after_space.is_some_and(is_latin))
}

/// Mirrors the private check of `text::pick`: a control character before any visible character.
fn control_before_visible(s: &[u8]) -> Option<bool> {
    for chunk in s.utf8_chunks() {
        for c in chunk.valid().chars() {
            if c.is_control() {
                return Some(true);
            }
            if !c.is_whitespace() {
                return Some(false);
            }
        }
        if !chunk.invalid().is_empty() {
            return Some(false);
        }
    }
    None
}

fn escape(p: &[u8]) -> String {
    let mut s = String::new();
    for chunk in p.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '\t' => s.push_str("\\t"),
                '\n' => s.push_str("\\n"),
                '\r' => s.push_str("\\r"),
                '\\' => s.push_str("\\\\"),
                c if c.is_control() => s.push_str(&format!("\\u{{{:04x}}}", c as u32)),
                c => s.push(c),
            }
        }
        for b in chunk.invalid() {
            s.push_str(&format!("\\x{b:02X}"));
        }
    }
    s
}

/// Probability sums over `tokens` by class; `skip` = how many bytes of each piece to skip before classifying (the
/// rest of the tail for covering tokens).
fn class_sums(e: &Engine, logits: &[f32], lse: f32, tokens: impl Iterator<Item = usize>, skip: usize) -> Value {
    let mut sums = [0f64; CLASSES.len()];
    let (mut sp_cyr, mut sp_lat, mut total, mut exact, mut n) = (0f64, 0f64, 0f64, 0f64, 0usize);
    for t in tokens {
        let p = (logits[t] - lse).exp() as f64;
        let piece = &e.pieces()[t];
        let rest = &piece[skip.min(piece.len())..];
        total += p;
        n += 1;
        if skip > 0 && rest.is_empty() {
            exact += p;
            continue;
        }
        let (c, a, b) = classify(rest);
        sums[c] += p;
        if a {
            sp_cyr += p;
        }
        if b {
            sp_lat += p;
        }
    }
    let mut v = serde_json::Map::new();
    for (i, name) in CLASSES.iter().enumerate() {
        v.insert(name.to_string(), json!(sums[i]));
    }
    v.insert("space_then_cyrillic".into(), json!(sp_cyr));
    v.insert("space_then_latin".into(), json!(sp_lat));
    if skip > 0 {
        v.insert("exactly_the_tail".into(), json!(exact));
    }
    v.insert("total".into(), json!(total));
    v.insert("tokens".into(), json!(n));
    Value::Object(v)
}

fn tok_json(e: &Engine, logits: &[f32], lse: f32, t: usize) -> Value {
    let lp = (logits[t] - lse) as f64;
    json!({"id": t, "piece": escape(&e.pieces()[t]), "lp": lp, "p": lp.exp()})
}

/// The `k` best of `tokens` by logit, ties by id.
fn best(logits: &[f32], mut tokens: Vec<usize>, k: usize) -> Vec<usize> {
    let cmp = |a: &usize, b: &usize| logits[*b].total_cmp(&logits[*a]).then(a.cmp(b));
    if tokens.len() > k && k > 0 {
        tokens.select_nth_unstable_by(k - 1, cmp);
        tokens.truncate(k);
    }
    tokens.sort_by(cmp);
    tokens.truncate(k);
    tokens
}

fn step_json(e: &Engine, logits: &[f32], healed: &[u8], generated: &[u8], chosen: Option<usize>, n: usize, k: usize) -> Value {
    let lse = text::log_sum_exp(logits);
    let markup = e.markup();
    let text_tokens = || (0..e.n_vocab).filter(move |&t| !markup[t]);
    let pending = generated.len() < healed.len();
    let rest: &[u8] = if pending { &healed[generated.len()..] } else { &[] };
    let mut v = json!({
        "step": n,
        "pending": pending,
        "rest": escape(rest),
        "chosen": chosen.map(|t| {
            let mut j = tok_json(e, logits, lse, t);
            j["eog"] = json!(e.is_eog(t as Token));
            j
        }),
        "top": best(logits, text_tokens().collect(), k).into_iter().map(|t| tok_json(e, logits, lse, t)).collect::<Vec<_>>(),
        "classes": class_sums(e, logits, lse, text_tokens(), 0),
    });
    if pending {
        let admissible: Vec<usize> = text_tokens().filter(|&t| !e.pieces()[t].is_empty() && text::admissible(rest, &e.pieces()[t])).collect();
        let (cover, part): (Vec<usize>, Vec<usize>) = admissible.into_iter().partition(|&t| e.pieces()[t].len() >= rest.len());
        v["cover_count"] = json!(cover.len());
        v["part_count"] = json!(part.len());
        v["cover_classes"] = class_sums(e, logits, lse, cover.iter().copied(), rest.len());
        v["cover"] = json!(
            best(logits, cover, k)
                .into_iter()
                .map(|t| {
                    let mut j = tok_json(e, logits, lse, t);
                    j["excluded_by_control"] = json!(control_before_visible(&e.pieces()[t][rest.len()..]) == Some(true));
                    j
                })
                .collect::<Vec<_>>()
        );
        v["part"] = json!(best(logits, part, k).into_iter().map(|t| tok_json(e, logits, lse, t)).collect::<Vec<_>>());
    }
    v
}

/// The loop of `Engine::suggest_with` (empty context, every word accepted) step by step, with the records of the
/// steps while the tail is pending and three after.
fn replay(e: &mut Engine, head: &Head, typed: &str, max_words: usize, k: usize) -> Result<(String, Vec<Value>, Vec<Token>), String> {
    let max_words = max_words.max(1);
    let budget = text::token_budget(max_words);
    let (prefix, healed) = split_tail(typed);
    let prompt = e.suggestion_prompt(head, "", prefix, budget)?;
    e.sync(&prompt, false, &mut || {})?;
    let healed = healed.as_bytes();
    let mut generated: Vec<u8> = Vec::new();
    let mut out = String::new();
    let (mut n, mut after) = (0usize, 0usize);
    let mut steps = Vec::new();
    while n < budget {
        let logits = if n == 0 { e.prompt_logits().to_vec() } else { e.logits(-1).to_vec() };
        let pick = text::pick(&logits, e.pieces(), e.markup(), healed, &generated);
        let pending = generated.len() < healed.len();
        if pending || after < 3 {
            steps.push(step_json(e, &logits, healed, &generated, pick, n, k));
            if !pending {
                after += 1;
            }
        }
        let Some(tok) = pick else { break };
        let tok = tok as Token;
        if e.is_eog(tok) || e.piece(tok).is_empty() {
            break;
        }
        generated.extend_from_slice(e.piece(tok));
        n += 1;
        let s = String::from_utf8_lossy(shown_part(&generated, healed));
        let (words, sentence_end, cut) = scan_words_max(&s, max_words);
        out = s[..cut].to_string();
        if words >= max_words || sentence_end || n == budget {
            break;
        }
        e.push(tok)?;
    }
    Ok((out, steps, prompt))
}

/// After `prompt`, the tokens the tokenizer writes `tail` with, then the free step and a greedy continuation.
fn forced(e: &mut Engine, prompt: &[Token], tail: &str, k: usize) -> Result<Value, String> {
    let tail_tokens = e.tokenize(tail, false, false);
    e.sync(prompt, false, &mut || {})?;
    for &t in &tail_tokens {
        e.push(t)?;
    }
    let logits = e.logits(-1).to_vec();
    let lse = text::log_sum_exp(&logits);
    let markup = e.markup();
    let text_tokens = || (0..e.n_vocab).filter(move |&t| !markup[t]);
    let top = best(&logits, text_tokens().collect(), k).into_iter().map(|t| tok_json(e, &logits, lse, t)).collect::<Vec<_>>();
    let classes = class_sums(e, &logits, lse, text_tokens(), 0);
    let mut cont: Vec<u8> = Vec::new();
    let mut lg = logits;
    for i in 0..8 {
        let Some(t) = text::pick(&lg, e.pieces(), e.markup(), b"", b"") else { break };
        if e.is_eog(t as Token) || e.pieces()[t].is_empty() {
            break;
        }
        cont.extend_from_slice(&e.pieces()[t]);
        if i == 7 {
            break;
        }
        e.push(t as Token)?;
        lg = e.logits(-1).to_vec();
    }
    Ok(json!({
        "tail_tokens": tail_tokens.iter().map(|&t| json!({"id": t, "piece": escape(e.piece(t))})).collect::<Vec<_>>(),
        "top": top,
        "classes": classes,
        "greedy_continuation": escape(&cont),
    }))
}

fn arguments() -> Result<BTreeMap<String, String>, String> {
    let mut args = BTreeMap::new();
    let mut input = std::env::args().skip(1);
    while let Some(key) = input.next() {
        if !["--lib", "--model", "--cases", "--out", "--top"].contains(&key.as_str()) {
            return Err(format!("unknown argument {key}"));
        }
        let value = input.next().ok_or_else(|| format!("missing value for {key}"))?;
        if args.insert(key.clone(), value).is_some() {
            return Err(format!("duplicate argument {key}"));
        }
    }
    Ok(args)
}

fn run() -> Result<usize, String> {
    let args = arguments()?;
    let need = |name: &str| args.get(name).map(String::as_str).ok_or_else(|| format!("{name} is required"));
    let k: usize = args.get("--top").map_or(Ok(15), |s| s.parse().map_err(|e| format!("--top: {e}")))?;
    let model_path = Path::new(need("--model")?);
    let cases: Cases = serde_json::from_str(&std::fs::read_to_string(need("--cases")?).map_err(|e| format!("--cases: {e}"))?)
        .map_err(|e| format!("--cases: {e}"))?;
    let api = ffi::bundle(Path::new(need("--lib")?), None, Some(quiet))?;
    let mut m = model::load(api, model_path, &ModelOptions::default())?;
    let name = model_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let head = model::head(&m.suggest, PromptFormat::Turn, &name);
    let e = &mut m.suggest;
    let mut results = Vec::new();
    let mut mismatches = 0;
    for case in &cases.cases {
        let max_words = case.max_words as usize;
        let production = e.suggest_with(&head, "", &case.typed, max_words, false, &mut |_| true, &mut || {})?.text;
        let (replayed, steps, prompt) = replay(e, &head, &case.typed, max_words, k)?;
        let matched = production == replayed;
        if !matched {
            mismatches += 1;
        }
        let (prefix, healed) = split_tail(&case.typed);
        let forced_branch = if !healed.is_empty() && healed.chars().all(char::is_whitespace) { Some(forced(e, &prompt, healed, k)?) } else { None };
        eprintln!("{}: match {matched}, production {:?}", case.name, production);
        results.push(json!({
            "name": case.name,
            "typed": escape(case.typed.as_bytes()),
            "prefix": escape(prefix.as_bytes()),
            "healed": escape(healed.as_bytes()),
            "prompt_tokens": prompt.len(),
            "production": production,
            "replayed": replayed,
            "match": matched,
            "steps": steps,
            "forced": forced_branch,
        }));
    }
    let (desc, size, _) = e.describe();
    let report = json!({
        "model": name,
        "model_desc": desc,
        "model_bytes": size,
        "n_vocab": e.n_vocab,
        "format": "turn",
        "top_k": k,
        "classes": CLASSES,
        "mismatches": mismatches,
        "cases": results,
    });
    let text = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    std::fs::write(need("--out")?, text).map_err(|e| format!("--out: {e}"))?;
    Ok(mismatches)
}

fn main() {
    match run() {
        Ok(mismatches) => eprintln!("done, {mismatches} mismatches"),
        Err(e) => {
            eprintln!("token_probe: {e}");
            std::process::exit(1);
        }
    }
}
