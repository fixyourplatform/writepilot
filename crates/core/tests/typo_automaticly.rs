//! Reproduction of a report that the model does not fix the word «automaticly». Not a product test: it pins
//! today's behaviour so the cause is shown by a run, not by reading.
//!
//! - `automaticly_is_a_typo_without_a_fix` passes today: the word is suspected (so «Don't show completions when typo
//!   suspected» silences the model) but no fix is found, because `automatically` is two edits away and
//!   `crate::typo` looks only one edit away.
//! - `two_edit_candidates_measurement` is `#[ignore]`: a measurement of one fix option (distance 2 against the
//!   frequency list), run by hand with `--ignored --nocapture`.

use std::collections::HashMap;
use std::time::Instant;

use spellbook::Dictionary;
use writepilot_core::typo::Speller;

#[test]
fn automaticly_is_a_typo_without_a_fix() {
    let s = Speller::builtin();
    // the word typed to its end, with a space, with punctuation and a space, inside a sentence
    for before in ["automaticly", "It saves automaticly ", "It saves automaticly, ", "Saved automaticly"] {
        let t = s.check(before, "").unwrap_or_else(|| panic!("{before:?} is not suspected"));
        assert_eq!(t.fix, None, "{before:?}: a fix appeared, the reproduction is out of date");
    }
    // the caret inside the word: the whole word is checked, still no fix
    let t = s.check("It saves automat", "icly the file").expect("suspected under the caret");
    assert_eq!(t.fix, None);
    // once the next word is started the word is not «the word being typed» any more: nothing is offered
    assert_eq!(s.check("It saves automaticly the", ""), None);
    // one edit away is fixed: the mechanism works, the distance is the limit
    assert_eq!(s.check("It saves automaticaly ", "").and_then(|t| t.fix).as_deref(), Some("automatically "));
    assert_eq!(s.check("It saves automaticlly ", "").and_then(|t| t.fix).as_deref(), Some("automatically "));
}

/// Optimal string alignment distance (Damerau-Levenshtein with adjacent swaps), capped: `None` above `max`.
fn osa(a: &[char], b: &[char], max: usize) -> Option<usize> {
    if a.len().abs_diff(b.len()) > max {
        return None;
    }
    let (n, m) = (a.len(), b.len());
    let mut d = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for j in 0..=m {
        d[0][j] = j;
    }
    for i in 1..=n {
        let mut best = usize::MAX;
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = v;
            best = best.min(v);
        }
        if best > max {
            return None;
        }
    }
    (d[n][m] <= max).then_some(d[n][m])
}

/// `typed` is `cand` with letters left out (only omissions: «automaticly» in «automatically»).
fn omitted_letters(typed: &str, cand: &str) -> bool {
    let mut c = cand.chars();
    typed.chars().all(|t| c.any(|x| x == t))
}

#[test]
#[ignore = "measurement for the TY report, run by hand: cargo test -p writepilot-core --test typo_automaticly -- --ignored --nocapture"]
fn two_edit_candidates_measurement() {
    let dict = Dictionary::new(include_str!("../dict/en_US.aff"), include_str!("../dict/en_US.dic")).unwrap();
    // the frequency list as the product reads it: only words the dictionary accepts
    let freq: Vec<(Vec<char>, String, u64)> = include_str!("../dict/en_50k.txt")
        .lines()
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let (w, n) = (it.next()?, it.next()?.parse::<u64>().ok()?);
            dict.check(w).then(|| (w.chars().collect(), w.to_string(), n))
        })
        .collect();
    let speller = Speller::builtin();
    let best2 = |word: &str| -> (Vec<(String, u64)>, f64) {
        let w: Vec<char> = word.chars().collect();
        let t = Instant::now();
        let mut found: HashMap<String, u64> = HashMap::new();
        for (c, s, n) in &freq {
            if osa(&w, c, 2) == Some(2) {
                found.insert(s.clone(), *n);
            }
        }
        let mut v: Vec<_> = found.into_iter().collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v.truncate(3);
        (v, t.elapsed().as_secs_f64() * 1000.0)
    };

    // common English misspellings that are two edits from the word (Wikipedia «commonly misspelled» style)
    let typos = [
        ("automaticly", "automatically"),
        ("basicly", "basically"),
        ("specificly", "specifically"),
        ("dramaticly", "dramatically"),
        ("publically", "publicly"),
        ("tommorow", "tomorrow"),
        ("reccomend", "recommend"),
        ("neccessary", "necessary"),
        ("milenium", "millennium"),
        ("embarased", "embarrassed"),
        ("acommodate", "accommodate"),
        ("enviromnent", "environment"),
    ];
    println!("== misspellings two edits away: one-edit fix today | top-3 at distance 2 | ms");
    let (mut top1, mut top1b) = (0, 0);
    for (typo, want) in typos {
        let today = speller.check(&format!("{typo} "), "").map(|t| t.fix);
        let (v, ms) = best2(typo);
        if v.first().is_some_and(|(w, _)| w == want) {
            top1 += 1;
        }
        // variant B: among distance-2 words, those that only add omitted letters to the typed word come first
        let b = v.iter().find(|(w, _)| omitted_letters(typo, w)).or(v.first()).map(|(w, _)| w.clone());
        if b.as_deref() == Some(want) {
            top1b += 1;
        }
        println!("{typo:>12} -> want {want:<13} today {today:?} | {v:?} | B {b:?} | {ms:.1}");
    }
    println!("top-1 right: by frequency {top1}/{n}, variant B {top1b}/{n}", n = typos.len());

    // words a person types on purpose that the dictionary does not know: a distance-2 fix here is a false correction
    let legit = [
        "gonna", "wanna", "kinda", "lol", "btw", "repo", "repos", "config", "async", "localhost", "webhook",
        "frontend", "backend", "kubectl", "qwen", "llama", "cuda", "vulkan", "tauri", "rustc", "github", "npm",
        "dedupe", "okay", "ok", "selfie", "emoji", "blockchain", "podcast", "covid", "zoomer", "vibe", "lowkey",
        "writepilot", "nginx", "lisbon", "ingvar", "brynja", "tamsin",
    ];
    println!("== intended words the dictionary rejects: suspected today | one-edit fix today | top at distance 2");
    let (mut suspected, mut fixed1, mut fixed2, mut fixed2b) = (0, 0, 0, 0);
    for w in legit {
        let today = speller.check(&format!("{w} "), "");
        let (v, _) = best2(w);
        if today.is_some() {
            suspected += 1;
            if today.as_ref().is_some_and(|t| t.fix.is_some()) {
                fixed1 += 1;
            } else if !v.is_empty() && w.chars().count() >= 4 {
                fixed2 += 1;
                if v.iter().any(|(c, _)| omitted_letters(w, c)) {
                    fixed2b += 1;
                }
            }
        }
        println!("{w:>12}: {:?} | {:?}", today.map(|t| t.fix), v.first());
    }
    println!(
        "of {}: suspected {suspected}, already get a one-edit fix {fixed1}, would newly get a distance-2 fix (len>=4) {fixed2}, of them only-omitted-letters candidates {fixed2b}",
        legit.len()
    );
}
