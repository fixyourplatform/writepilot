//! Typos in the word being typed.
//!
//! A word is checked by the hunspell dictionaries in `dict/` ([`spellbook`]); fixes are dictionary words one edit
//! away, ordered by the frequency lists in `dict/` and by how likely the edit is on a keyboard. hunspell's own
//! suggestions are not used: they are slow and not ordered by frequency.
//!
//! - The word being typed (letters right before the caret) is a typo only if the dictionary rejects it and no
//!   dictionary word starts with it: otherwise every unfinished word would look like a typo.
//! - A word just finished by a space (or punctuation and a space, at most [`MAX_TAIL`] characters, no line break) is
//!   checked by the dictionary alone.
//! - Not checked: one letter, all capitals, a capital past the first letter, tokens with digits, `@`, `/`, `\`, `_`,
//!   `#` or an inner `.`, and letters of a script without a dictionary (English for Latin, Russian for Cyrillic).

use std::collections::HashMap;
use std::fmt;

use spellbook::Dictionary;

/// The word just finished counts as «the word being typed» while the caret is at most this many characters past it.
pub const MAX_TAIL: usize = 3;
/// Longer words are not checked: one-edit candidates grow with the length on every key press.
pub const MAX_WORD_CHARS: usize = 30;
/// Penalty for swapping two neighbouring letters.
pub const PENALTY_TRANSPOSE: f64 = 0.5;
/// Penalty for a doubled letter typed once, or a single letter typed twice.
pub const PENALTY_DOUBLE: f64 = 0.5;
/// Penalty for «е» typed for «ё» and back.
pub const PENALTY_YO: f64 = 0.3;
/// Penalty for a neighbouring key on the keyboard (ЙЦУКЕН, QWERTY).
pub const PENALTY_ADJACENT: f64 = 1.2;
/// Penalty for any other replaced, missing or extra letter.
pub const PENALTY_OTHER: f64 = 3.0;
/// Added when the edit touches the first letter (people rarely get the first letter wrong).
pub const PENALTY_FIRST_LETTER: f64 = 2.0;
/// Most words in one scoring request: the word as typed and its candidates. The suggestion context of
/// the engine holds 6 sequences, one of them the suggestion itself.
pub const MAX_SCORED: usize = 5;
/// Words two edits away are looked for only from this many letters: in a shorter word almost anything is two edits
/// away.
pub const MIN_TWO_EDIT_LETTERS: usize = 5;
/// A candidate is offered only when the model scores it more than this (natural log) above the word as typed:
/// a margin that keeps the typed word unless the model clearly prefers another.
pub const MIN_LOGPROB_DELTA: f64 = 0.5;

/// The word being typed is suspected to be a typo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Typo {
    /// Characters (Unicode scalar values) before the caret that the fix replaces: the word and what follows it.
    pub delete_chars: usize,
    /// Characters right after the caret that the fix replaces too: the rest of a word the caret stands inside or
    /// before; 0 at the end of a word.
    pub delete_after: usize,
    /// Those characters as typed (before the caret, then after it).
    pub typed: String,
    /// The fix with the same characters after the word; `None` when no dictionary word is one edit away.
    pub fix: Option<String>,
    /// The next best fix in the same form, shown in place 3 of the suggestion strip.
    pub second: Option<String>,
    /// The whole word as typed, without what follows it.
    pub word: String,
    /// What follows the finished word up to the caret (punctuation and spaces); empty inside a word.
    pub tail: String,
    /// Words the model scores against `word`, in the dictionary's order and the word's case, without
    /// the tail: one edit away, or two edits away when nothing is one edit away. `fix` and `second` are the first two
    /// of the one-edit ones, the fixes when the model does not answer.
    pub candidates: Vec<String>,
}

impl Typo {
    /// Candidate `c` in the form of a fix: with the characters that followed the word.
    pub fn fix_with(&self, c: &str) -> String {
        format!("{c}{}", self.tail)
    }
}

/// The candidates to offer after the model scored them: `scores[0]` is the word as typed, `scores[i]`
/// candidate `i - 1`. Returns the indices (into the candidates) of the best one and the next best whose score is more
/// than `min_delta` above the typed word's; equal scores keep the dictionary's order. `None`
/// first: the model prefers the word as typed.
pub fn choose(scores: &[f64], min_delta: f64) -> (Option<usize>, Option<usize>) {
    let Some((&typed, cands)) = scores.split_first() else { return (None, None) };
    let mut order: Vec<usize> = (0..cands.len()).filter(|&i| cands[i].is_finite() && cands[i] > typed + min_delta).collect();
    order.sort_by(|&a, &b| cands[b].total_cmp(&cands[a]).then(a.cmp(&b)));
    (order.first().copied(), order.get(1).copied())
}

/// Optimal string alignment distance of `a` and `b` if it is at most `max`.
fn osa(a: &[char], b: &[char], max: usize) -> Option<usize> {
    let (n, m) = (a.len(), b.len());
    if n.abs_diff(m) > max {
        return None;
    }
    let mut d = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for j in 0..=m {
        d[0][j] = j;
    }
    for i in 1..=n {
        let mut row_min = usize::MAX;
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = v;
            row_min = row_min.min(v);
        }
        if row_min > max {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Script {
    Latin,
    Cyrillic,
}

fn script(c: char) -> Option<Script> {
    if c.is_ascii_alphabetic() || (('\u{C0}'..='\u{24F}').contains(&c) && c.is_alphabetic()) {
        Some(Script::Latin)
    } else if ('\u{400}'..='\u{4FF}').contains(&c) && c.is_alphabetic() {
        Some(Script::Cyrillic)
    } else {
        None
    }
}

fn joiner(c: char) -> bool {
    matches!(c, '\'' | '’' | '-')
}

fn word_char(c: char) -> bool {
    c.is_alphabetic() || joiner(c)
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// Physical key positions of the letter rows: a row is shifted right of the one above by its offset.
const OFFSETS: [f64; 3] = [0.0, 0.25, 0.75];
const ROWS_EN: [&str; 3] = ["qwertyuiop", "asdfghjkl", "zxcvbnm"];
const ROWS_RU: [&str; 3] = ["йцукенгшщзхъ", "фывапролджэ", "ячсмитьбю"];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Edit {
    Transpose,
    Double,
    Yo,
    Adjacent,
    Other,
}

impl Edit {
    fn penalty(self) -> f64 {
        match self {
            Edit::Transpose => PENALTY_TRANSPOSE,
            Edit::Double => PENALTY_DOUBLE,
            Edit::Yo => PENALTY_YO,
            Edit::Adjacent => PENALTY_ADJACENT,
            Edit::Other => PENALTY_OTHER,
        }
    }
}

/// One language: its dictionary, the words typed text may be the start of, word frequencies, keyboard.
struct Lang {
    dict: Dictionary,
    /// Sorted, lower case: stems of `.dic` and words of the frequency list the dictionary accepts.
    starts: Vec<String>,
    /// Occurrences of a lower-case word in the frequency list.
    freq: HashMap<String, u64>,
    /// Prefixes of the `PFX` rules of `.aff`, lower case.
    prefixes: Vec<String>,
    alphabet: Vec<char>,
    rows: [&'static str; 3],
}

impl Lang {
    fn load(aff: &str, dic: &str, freq: &str, alphabet: &str, rows: [&'static str; 3]) -> Lang {
        let dict = Dictionary::new(aff, dic).expect("the built-in dictionary parses");
        let mut starts: Vec<String> = dic
            .lines()
            .skip(1)
            .filter_map(|l| l.split(['/', '\t', ' ']).next())
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect();
        let mut counts = HashMap::new();
        for line in freq.lines() {
            let mut it = line.split_whitespace();
            let (Some(w), Some(n)) = (it.next(), it.next().and_then(|n| n.parse::<u64>().ok()))
            else {
                continue;
            };
            // the list comes from subtitles and has misspellings («helo», «здраствуйте»): only accepted words count
            if dict.check(w) || dict.check(&capitalize(w)) {
                counts.insert(w.to_string(), n);
                starts.push(w.to_string());
            }
        }
        starts.sort_unstable();
        starts.dedup();
        let prefixes = aff
            .lines()
            .filter_map(|l| {
                let f: Vec<&str> = l.split_whitespace().collect();
                (f.len() >= 5 && f[0] == "PFX")
                    .then(|| f[3].split('/').next().unwrap_or("").to_lowercase())
            })
            .filter(|p| !p.is_empty() && p != "0")
            .collect();
        Lang {
            dict,
            starts,
            freq: counts,
            prefixes,
            alphabet: alphabet.chars().collect(),
            rows,
        }
    }

    fn accepts(&self, word: &str) -> bool {
        self.dict.check(word) || self.dict.check(&word.to_lowercase())
    }

    /// Some dictionary word starts with `lower` (lower case).
    fn begins_word(&self, lower: &str) -> bool {
        let starts = |p: &str| {
            let i = self.starts.partition_point(|w| w.as_str() < p);
            self.starts.get(i).is_some_and(|w| w.starts_with(p))
        };
        starts(lower)
            || self.prefixes.iter().any(|p| {
                lower.len() > p.len() && lower.starts_with(p.as_str()) && starts(&lower[p.len()..])
            })
    }

    fn position(&self, c: char) -> Option<(f64, f64)> {
        self.rows.iter().enumerate().find_map(|(r, row)| {
            row.chars()
                .position(|k| k == c)
                .map(|i| (r as f64, i as f64 + OFFSETS[r]))
        })
    }

    fn adjacent(&self, a: char, b: char) -> bool {
        match (self.position(a), self.position(b)) {
            (Some((ra, xa)), Some((rb, xb))) => (ra - rb).abs() <= 1.0 && (xa - xb).abs() <= 1.0,
            _ => false,
        }
    }

    fn replace_kind(&self, from: char, to: char) -> Edit {
        if matches!((from, to), ('е', 'ё') | ('ё', 'е')) {
            Edit::Yo
        } else if self.adjacent(from, to) {
            Edit::Adjacent
        } else {
            Edit::Other
        }
    }

    /// Words one edit away from `lower`, with the smallest penalty of an edit that gives each.
    fn edits(&self, lower: &str) -> HashMap<String, f64> {
        let w: Vec<char> = lower.chars().collect();
        let n = w.len();
        let mut out: HashMap<String, f64> = HashMap::new();
        let mut add = |chars: Vec<char>, edit: Edit, first: bool| {
            let p = edit.penalty() + if first { PENALTY_FIRST_LETTER } else { 0.0 };
            let e = out.entry(chars.into_iter().collect()).or_insert(p);
            *e = e.min(p);
        };
        for i in 0..n {
            let mut d = w.clone();
            d.remove(i);
            let doubled = (i > 0 && w[i - 1] == w[i]) || (i + 1 < n && w[i + 1] == w[i]);
            add(d, if doubled { Edit::Double } else { Edit::Other }, i == 0);
            if i + 1 < n && w[i] != w[i + 1] {
                let mut t = w.clone();
                t.swap(i, i + 1);
                add(t, Edit::Transpose, i == 0);
            }
            for &c in &self.alphabet {
                if c != w[i] {
                    let mut r = w.clone();
                    r[i] = c;
                    add(r, self.replace_kind(w[i], c), i == 0);
                }
            }
        }
        for i in 0..=n {
            for &c in &self.alphabet {
                let mut ins = w.clone();
                ins.insert(i, c);
                let doubled = (i > 0 && w[i - 1] == c) || (i < n && w[i] == c);
                add(
                    ins,
                    if doubled { Edit::Double } else { Edit::Other },
                    i == 0,
                );
            }
        }
        out.remove(lower);
        out
    }

    /// The two best fixes of `lower` in the dictionary's own case, best first.
    fn fixes(&self, lower: &str) -> Vec<String> {
        let capital = capitalize(lower);
        if self.dict.check(&capital) {
            return vec![capital]; // known only with a capital: «москва» → «Москва»
        }
        let mut ranked: Vec<((bool, f64), String)> = Vec::new();
        for (cand, penalty) in self.edits(lower) {
            let form = if self.dict.check(&cand) {
                cand.clone()
            } else {
                let c = capitalize(&cand);
                if !self.dict.check(&c) {
                    continue;
                }
                c
            };
            let score = match self.freq.get(&cand) {
                Some(&n) => (true, (n as f64).ln() - penalty),
                None => (false, -penalty),
            };
            if !ranked.iter().any(|(_, f)| *f == form) {
                ranked.push((score, form));
            }
        }
        // a word in the frequency list first, then the higher score, then the alphabet (for a stable result)
        ranked.sort_by(|(a, fa), (b, fb)| b.0.cmp(&a.0).then(b.1.total_cmp(&a.1)).then(fa.cmp(fb)));
        ranked.into_iter().take(MAX_SCORED - 1).map(|(_, f)| f).collect()
    }

    /// Words of the frequency list two edits from `lower` that the dictionary accepts, best first: those made of
    /// `lower` by adding left-out letters, then the more frequent.
    fn two_edits(&self, lower: &str) -> Vec<String> {
        let w: Vec<char> = lower.chars().collect();
        let n = w.len();
        let mut found: Vec<(bool, u64, &str)> = self
            .freq
            .iter()
            .filter(|(c, _)| c.len().abs_diff(lower.len()) <= 2 * 4 && c.chars().count().abs_diff(n) <= 2)
            .filter(|(c, _)| osa(&w, &c.chars().collect::<Vec<_>>(), 2) == Some(2))
            .filter(|(c, _)| self.dict.check(c))
            .map(|(c, &f)| (omitted_letters(lower, c), f, c.as_str()))
            .collect();
        found.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(b.2)));
        found.into_iter().take(MAX_SCORED - 1).map(|(_, _, c)| c.to_string()).collect()
    }

    /// Fixes of `lower` to offer without the model (one edit away) and the candidates for the model: the one-edit
    /// ones, or two edits away when there are none and the word is long enough.
    fn fixes_and_candidates(&self, lower: &str) -> (Vec<String>, Vec<String>) {
        let fixes = self.fixes(lower);
        if !fixes.is_empty() || lower.chars().count() < MIN_TWO_EDIT_LETTERS {
            return (fixes.clone(), fixes);
        }
        (fixes, self.two_edits(lower))
    }
}

/// The spell checker for English and Russian.
pub struct Speller {
    en: Lang,
    ru: Lang,
}

impl fmt::Debug for Speller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Speller")
            .field("en_words", &self.en.starts.len())
            .field("ru_words", &self.ru.starts.len())
            .finish()
    }
}

impl Speller {
    /// The dictionaries built into the program; loading takes a fraction of a second, so do it once, off the hook.
    pub fn builtin() -> Speller {
        Speller {
            en: Lang::load(
                include_str!("../dict/en_US.aff"),
                include_str!("../dict/en_US.dic"),
                include_str!("../dict/en_50k.txt"),
                "abcdefghijklmnopqrstuvwxyz'",
                ROWS_EN,
            ),
            ru: Lang::load(
                include_str!("../dict/ru_RU.aff"),
                include_str!("../dict/ru_RU.dic"),
                include_str!("../dict/ru_50k.txt"),
                "абвгдеёжзийклмнопрстуфхцчшщъыьэюя",
                ROWS_RU,
            ),
        }
    }

    fn lang(&self, s: Script) -> &Lang {
        match s {
            Script::Latin => &self.en,
            Script::Cyrillic => &self.ru,
        }
    }

    /// The word at the caret in a field holding `before` and `after` the caret, if it is suspected to be a typo.
    ///
    /// With a letter right after the caret (the caret at the start or inside a word) the whole word is checked, its
    /// letters on both sides of the caret, by the dictionary alone, and the fix replaces the whole word: so a
    /// typo before or after the caret is fixed alike.
    /// Otherwise the word that ends at the caret.
    pub fn check(&self, before: &str, after: &str) -> Option<Typo> {
        let rest_end = after.char_indices().find(|&(_, c)| !word_char(c)).map_or(after.len(), |(i, _)| i);
        let rest = after[..rest_end].trim_end_matches(joiner);
        if rest.chars().next().is_some_and(char::is_alphabetic) {
            return self.check_under_caret(before, rest, after);
        }
        if after.chars().next().is_some_and(char::is_alphanumeric) {
            return None; // a digit or a joiner after the caret: not a word to check
        }
        // what follows the finished word: punctuation and spaces
        let tail_start = before
            .char_indices()
            .rev()
            .take_while(|&(_, c)| !c.is_alphanumeric())
            .last()
            .map_or(before.len(), |(i, _)| i);
        let tail = &before[tail_start..];
        let finished = !tail.is_empty();
        if finished
            && (tail.chars().count() > MAX_TAIL
                || !tail.ends_with(' ')
                || tail.chars().any(|c| c.is_whitespace() && c != ' '))
        {
            return None;
        }
        let head = &before[..tail_start];
        let word_start = head
            .char_indices()
            .rev()
            .take_while(|&(_, c)| word_char(c))
            .last()
            .map_or(head.len(), |(i, _)| i);
        let mut word = &head[word_start..];
        let lead = word.len() - word.trim_start_matches(joiner).len();
        let word_start = word_start + lead;
        word = &word[lead..];
        if word.ends_with(joiner) {
            return None; // «don'» or «что-»: the word goes on
        }
        let letters: Vec<char> = word.chars().filter(|c| c.is_alphabetic()).collect();
        if letters.len() < 2
            || word.chars().count() > MAX_WORD_CHARS
            || letters.iter().all(|c| c.is_uppercase())
            || word.chars().skip(1).any(char::is_uppercase)
        {
            return None;
        }
        let token_start = head[..word_start]
            .rfind(char::is_whitespace)
            .map_or(0, |i| {
                i + head[i..].chars().next().map_or(1, char::len_utf8)
            });
        let suffix_end = if finished {
            0
        } else {
            after.find(char::is_whitespace).unwrap_or(after.len())
        };
        let token = format!(
            "{}{}{}",
            &head[token_start..word_start],
            word,
            &after[..suffix_end]
        );
        if token_is_code(&token) {
            return None;
        }
        let s = script(letters[0])?;
        if letters.iter().any(|&c| script(c) != Some(s)) {
            return None;
        }
        let lang = self.lang(s);
        if lang.accepts(word) {
            return None;
        }
        let lower = word.to_lowercase();
        if !finished && lang.begins_word(&lower) {
            return None;
        }
        let (fixes, candidates) = lang.fixes_and_candidates(&lower);
        let case = |f: String| if word.chars().next().is_some_and(char::is_uppercase) { capitalize(&f) } else { f };
        let mut fixes = fixes.into_iter().map(|f| format!("{}{tail}", case(f)));
        let (fix, second) = (fixes.next(), fixes.next());
        let typed = before[word_start..].to_string();
        Some(Typo {
            delete_chars: typed.chars().count(),
            delete_after: 0,
            typed,
            fix,
            second,
            word: word.to_string(),
            tail: tail.to_string(),
            candidates: candidates.into_iter().map(case).collect(),
        })
    }
}

impl Speller {
    /// The whole word around the caret: `rest` is its part after the caret (it starts with a letter).
    fn check_under_caret(&self, before: &str, rest: &str, after: &str) -> Option<Typo> {
        let head_start = before
            .char_indices()
            .rev()
            .take_while(|&(_, c)| word_char(c))
            .last()
            .map_or(before.len(), |(i, _)| i);
        let head = before[head_start..].trim_start_matches(joiner);
        let word_start = before.len() - head.len();
        let word = format!("{head}{rest}");
        let letters: Vec<char> = word.chars().filter(|c| c.is_alphabetic()).collect();
        if letters.len() < 2
            || word.chars().count() > MAX_WORD_CHARS
            || letters.iter().all(|c| c.is_uppercase())
            || word.chars().skip(1).any(char::is_uppercase)
        {
            return None;
        }
        let token_start = before[..word_start]
            .rfind(char::is_whitespace)
            .map_or(0, |i| i + before[i..].chars().next().map_or(1, char::len_utf8));
        let token_end = after.find(char::is_whitespace).unwrap_or(after.len());
        if token_is_code(&format!("{}{}", &before[token_start..], &after[..token_end])) {
            return None;
        }
        let s = script(letters[0])?;
        if letters.iter().any(|&c| script(c) != Some(s)) {
            return None;
        }
        let lang = self.lang(s);
        if lang.accepts(&word) {
            return None;
        }
        // the word has letters after the caret: it is not being typed at its end, the dictionary alone decides
        let (fixes, candidates) = lang.fixes_and_candidates(&word.to_lowercase());
        let case = |f: String| if word.chars().next().is_some_and(char::is_uppercase) { capitalize(&f) } else { f };
        let mut fixes = fixes.into_iter().map(case);
        let (fix, second) = (fixes.next(), fixes.next());
        let candidates = candidates.into_iter().map(case).collect();
        Some(Typo { delete_chars: head.chars().count(), delete_after: rest.chars().count(), typed: word.clone(), fix, second, word, tail: String::new(), candidates })
    }
}

/// Addresses and code: digits, `@`, `/`, `\`, `_`, `#`, or a `.` followed by a letter or digit.
fn token_is_code(token: &str) -> bool {
    let chars: Vec<char> = token.chars().collect();
    chars.iter().enumerate().any(|(i, &c)| {
        c.is_ascii_digit()
            || matches!(c, '@' | '/' | '\\' | '_' | '#')
            || (c == '.' && chars.get(i + 1).is_some_and(|n| n.is_alphanumeric()))
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::{Arc, OnceLock};

    /// The built-in dictionaries, loaded once for all tests.
    pub(crate) fn speller() -> Arc<Speller> {
        static S: OnceLock<Arc<Speller>> = OnceLock::new();
        S.get_or_init(|| Arc::new(Speller::builtin())).clone()
    }

    fn fix(before: &str) -> Option<Option<String>> {
        speller().check(before, "").map(|t| t.fix)
    }

    #[test]
    fn long_words_are_not_checked() {
        let at_limit = format!("Ну {}", "ы".repeat(MAX_WORD_CHARS));
        assert_eq!(
            fix(&at_limit),
            Some(None),
            "an unknown word of 30 letters is suspected"
        );
        let over = format!("Ну {}", "ы".repeat(MAX_WORD_CHARS + 1));
        assert_eq!(fix(&over), None);
        assert_eq!(fix(&"ы".repeat(200)), None);
    }

    #[test]
    fn typos_get_the_likely_fix() {
        let cases = [
            ("Ну превет", "привет"),
            ("здраствуйте", "здравствуйте"),
            ("мой компютер", "компьютер"),
            ("I will recieve", "receive"),
            ("teh ", "the "),
            ("Превет", "Привет"),
            ("в москва ", "в Москва "),
            ("helo ", "hello "),
            ("Ну превет", "привет"),
        ];
        for (before, want) in cases {
            let t = speller()
                .check(before, "")
                .unwrap_or_else(|| panic!("{before:?} is a typo"));
            let want_typed = before
                .rsplit(' ')
                .find(|w| !w.is_empty())
                .unwrap()
                .to_string()
                + if before.ends_with(' ') { " " } else { "" };
            let want_fix = want
                .rsplit(' ')
                .find(|w| !w.is_empty())
                .unwrap()
                .to_string()
                + if want.ends_with(' ') { " " } else { "" };
            assert_eq!(t.typed, want_typed, "{before:?}");
            assert_eq!(t.fix.as_deref(), Some(want_fix.as_str()), "{before:?}");
            assert_eq!(t.delete_chars, want_typed.chars().count());
        }
    }

    /// The strip shows the second best fix: the same order, one place lower, in the typed form.
    #[test]
    fn the_second_fix_is_the_next_in_the_same_order_and_form() {
        let t = speller().check("Ну приьвет", "").expect("a typo");
        assert_eq!((t.fix.as_deref(), t.second.as_deref()), (Some("привет"), Some("привьет")));
        let t = speller().check("Превет ", "").expect("a typo");
        assert_eq!(t.fix.as_deref(), Some("Привет "));
        assert!(t.second.as_deref().is_some_and(|s| s.starts_with(char::is_uppercase) && s.ends_with(' ') && s != "Привет "), "{t:?}");
        let t = speller().check("в москва ", "").expect("a typo");
        assert_eq!((t.fix.as_deref(), t.second.as_deref()), (Some("Москва "), None), "known only with a capital: one fix");
    }

    /// Every prefix of every word of these sentences, typed letter by letter, is not a typo.
    #[test]
    fn unfinished_words_of_real_sentences_are_not_typos() {
        let corpus = [
            "Сегодня я пишу письмо другу, потому что не видел его три дня.",
            "Мы встретимся завтра утром возле нового торгового центра.",
            "Пожалуйста, пришлите мне документы до конца недели.",
            "Ёлка стояла в углу, и всё было готово к празднику.",
            "I don't think we should be unhappy about the results.",
            "Could you please send me the updated schedule tomorrow?",
            "She wasn't sure whether the meeting had been rescheduled.",
            "Thanks for the quick reply, I'll check it tonight.",
        ];
        let mut flagged = Vec::new();
        for sentence in corpus {
            let mut before = String::new();
            for c in sentence.chars() {
                before.push(c);
                if let Some(t) = speller().check(&before, "") {
                    flagged.push((before.clone(), t));
                }
            }
        }
        assert_eq!(flagged, vec![]);
    }

    #[test]
    fn finished_word_is_checked_by_the_dictionary_alone() {
        assert_eq!(
            speller().check("helo", ""),
            None,
            "«helo» is the start of «helot» while it is being typed"
        );
        assert_eq!(fix("helo "), Some(Some("hello ".into())));
        assert_eq!(
            fix("helo, "),
            Some(Some("hello, ".into())),
            "punctuation and a space stay after the fix"
        );
        assert_eq!(fix("Превет! "), Some(Some("Привет! ".into())));
        assert_eq!(
            speller().check("helo,", ""),
            None,
            "not finished: no space yet"
        );
        assert_eq!(
            speller().check("helo    ", ""),
            None,
            "more than three characters past the word"
        );
        assert_eq!(speller().check("helo\n", ""), None, "a line break ends it");
        assert_eq!(
            speller().check("helo there", ""),
            None,
            "the next word is being typed"
        );
        let t = speller().check("Ну превет, ", "").unwrap();
        assert_eq!((t.delete_chars, t.typed.as_str()), (8, "превет, "));
    }

    #[test]
    fn word_without_a_fix_is_still_a_typo() {
        assert_eq!(fix("Я ывапрол "), Some(None));
        assert_eq!(fix("Я ывапрол"), Some(None));
        // «седня» has a rare dictionary word one edit away, outside the frequency list: it is still offered
        assert_eq!(fix("Я седня "), Some(Some("садня ".into())));
    }

    #[test]
    fn what_is_not_checked() {
        for before in [
            "Я",       // one letter
            "NASA ",   // abbreviation
            "ПРЕВЕТ ", // all capitals
            "iPhone ", // a capital past the first letter
            "McDonalds ",
            "write to john@exmaple.com",
            "see exmaple.com ",
            "user_naem",
            "abc123",
            "#hashtg ",
            "C:\\Windws",
            "path/to/fiel",
            "превет123",
            "Привет wrold мир",
            "γεια ",  // a script without a dictionary
            "превeт", // Cyrillic with a Latin «e» inside
        ] {
            assert_eq!(speller().check(before, ""), None, "{before:?}");
        }
        assert_eq!(speller().check("превет", "1"), None, "a digit after the caret");
        assert_eq!(
            speller().check("превет", ".ru"),
            None,
            "an address after the caret"
        );
        assert!(
            speller().check("превет", ", как дела").is_some(),
            "punctuation after the caret is not part of the word"
        );
    }

    /// The caret anywhere in a misspelled word, the whole word is
    /// checked and its fix replaces it whole.
    #[test]
    fn the_whole_word_under_the_caret_is_checked() {
        let under = |before: &str, after: &str| speller().check(before, after).map(|t| (t.delete_chars, t.delete_after, t.typed, t.fix));
        let issues = Some((3, 3, "Isseus".to_string(), Some("Issues".to_string())));
        assert_eq!(under("Мы закрыли задачу Iss", "eus и"), issues, "«Iss|eus»");
        assert_eq!(under("задачу ", "Isseus и").map(|t| (t.0, t.1)), Some((0, 6)), "at the start of the word");
        assert_eq!(under("задачу Isseus", " и").map(|t| (t.0, t.1)), Some((6, 0)), "at its end");
        assert_eq!(under("Я напишу тебе пре", "вет!").map(|t| (t.1, t.3)), Some((3, Some("привет".to_string()))));
        // a correct word, an address, a word cut by a digit: nothing
        assert_eq!(under("Мы закрыли Iss", "ues и"), None);
        assert_eq!(under("пишите на mail.exa", "mple.com"), None);
        assert_eq!(under("пре", "вет2"), None);
        assert_eq!(under("Iss", "UES"), None, "a capital after the first letter");
    }

    #[test]
    fn correct_words_in_any_case_are_not_typos() {
        for before in [
            "Привет ",
            "привет ",
            "Москва ",
            "Hello ",
            "hello ",
            "don't ",
            "что-то ",
            "ещё ",
            "ёлка ",
        ] {
            assert_eq!(speller().check(before, ""), None, "{before:?}");
        }
    }

    #[test]
    fn keyboard_neighbours_and_the_first_letter() {
        let ru = &speller().ru;
        assert!(ru.adjacent('к', 'е') && ru.adjacent('ф', 'я') && ru.adjacent('в', 'с'));
        assert!(!ru.adjacent('е', 'и') && !ru.adjacent('й', 'ъ'));
        let en = &speller().en;
        assert!(en.adjacent('o', 'p') && en.adjacent('a', 'z') && en.adjacent('h', 'n'));
        assert!(!en.adjacent('q', 'p') && !en.adjacent('a', 'c'));
        let e = en.edits("helo");
        assert_eq!(e["hello"], PENALTY_DOUBLE);
        assert_eq!(e["help"], PENALTY_ADJACENT);
        assert_eq!(e["hero"], PENALTY_OTHER);
        assert_eq!(e["elo"], PENALTY_OTHER + PENALTY_FIRST_LETTER);
        assert_eq!(e["ehlo"], PENALTY_TRANSPOSE + PENALTY_FIRST_LETTER);
        assert_eq!(ru.edits("еще")["ещё"], PENALTY_YO);
    }

    #[test]
    fn two_edit_candidates_when_nothing_is_one_edit_away() {
        let t = speller().check("It saves automaticly ", "").expect("a typo");
        assert_eq!(t.fix, None, "no fix without the model: nothing is one edit away");
        assert_eq!(t.word, "automaticly");
        assert_eq!(t.tail, " ");
        assert_eq!(t.candidates.first().map(String::as_str), Some("automatically"));
        assert!(t.candidates.len() <= MAX_SCORED - 1);
        assert_eq!(t.fix_with("automatically"), "automatically ");
        // a capital stays; inside the word there is no tail
        let t = speller().check("Automaticly", "").expect("a typo");
        assert_eq!(t.candidates.first().map(String::as_str), Some("Automatically"));
        let t = speller().check("It saves automat", "icly the file").expect("a typo");
        assert_eq!((t.word.as_str(), t.tail.as_str()), ("automaticly", ""));
        assert_eq!(t.candidates.first().map(String::as_str), Some("automatically"));
        // one-edit candidates stay as they were, and the short word gets no two-edit ones
        let t = speller().check("Ну превет ", "").expect("a typo");
        assert_eq!(t.candidates.first().map(String::as_str), Some("привет"));
        assert_eq!(t.fix.as_deref(), Some("привет "));
        assert!(speller().check("Это zxqv ", "").is_none_or(|t| t.candidates.is_empty()));
    }

    #[test]
    fn choose_takes_the_best_candidate_above_the_threshold() {
        // the typed word first, then the candidates
        assert_eq!(choose(&[-20.0, -15.0, -10.0], 2.0), (Some(1), Some(0)));
        assert_eq!(choose(&[-20.0, -19.0, -10.0], 2.0), (Some(1), None), "the first is below the threshold");
        assert_eq!(choose(&[-10.0, -11.0, -9.0], 2.0), (None, None), "the model prefers the typed word");
        assert_eq!(choose(&[-10.0, -8.0], 2.0), (None, None), "exactly at the threshold does not count");
        assert_eq!(choose(&[-10.0, -7.9], 2.0), (Some(0), None));
        assert_eq!(choose(&[-20.0, -12.0, -12.0], 2.0), (Some(0), Some(1)), "a tie keeps the dictionary's order");
        assert_eq!(choose(&[-20.0, f64::NAN, -12.0], 2.0), (Some(1), None), "a broken score is never chosen");
        assert_eq!(choose(&[-20.0], 2.0), (None, None));
        assert_eq!(choose(&[], 2.0), (None, None));
    }
}
