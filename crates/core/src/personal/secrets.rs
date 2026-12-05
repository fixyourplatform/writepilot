//! Removal of passwords, keys and other credentials from a field's text before it is recorded.
//! Passwords, API keys and other credentials it detects are removed before anything is stored: the
//! secret is cut out, the rest of the text stays.
//!
//! Contract: the search runs over the whole text of the field, before any cut to the recorded length (a cut could
//! remove the word «password» and keep the password, or split a PEM block so no rule sees it). Every match is removed
//! as a whole range, including a multi-line PEM key, widened to the edges of the non-space tokens it touches;
//! overlapping ranges are merged.
//!
//! Sources, in this order:
//!
//! 1. **gitleaks v8.30.1** (MIT, `crates/core/data/gitleaks/`): every rule of the default configuration with the
//!    semantics of `detect/detect.go` and `config/allowlist.go` of that tag:
//!    - `keywords`: the rule runs only if one of them occurs in the lower-cased text; a rule without keywords always runs;
//!    - `regex` with Go RE2 syntax: compiled as a byte regex with Unicode off, so `\w`, `\d`, `\s`, `\b` are ASCII as
//!      in Go;
//!    - the secret: the match trimmed of line feeds, then the regex is run again on it and the secret is the group
//!      `secretGroup`, or without it the first non-empty group;
//!    - `entropy`: Shannon entropy of the secret (distinct characters, length in bytes), a finding at or below the
//!      threshold is dropped;
//!    - the global `[allowlist]` and the rule's `[[rules.allowlists]]`: `regexes` against the secret, the match or the
//!      line (`regexTarget`), `stopwords` contained in the lower-cased secret, `condition` OR or AND.
//!
//!    A field has no file path: a rule with `path` runs only if its path pattern matches the empty path (none does),
//!    allowlist `paths` and `commits` never match (with `condition = "AND"` such an allowlist never allows).
//!
//!    Left out of gitleaks, with the reason: the decoding passes (base64, hex, percent encoding inside source files),
//!    because a person's text is not an encoded file; the inline marker `gitleaks:allow`, because it is a marker for
//!    source code and would let a pasted line with a key through.
//!
//!    Adapted: most token rules of gitleaks require the token to be followed by a quote, a space, `;` or the end
//!    (`(?:[\x60'"\s;]|\\[nr]|$)`), which fits code but not prose, where a key is followed by `.`, `,` or `)`. The
//!    rules therefore also run over a copy of the text in which closing punctuation before a space or the end is
//!    replaced by spaces of the same byte length, so the ranges of both passes refer to the same text.
//!
//! 2. **detect-secrets v1.5.0** (Yelp, Apache License 2.0, `detect_secrets/plugins/`): basic authentication in a URL
//!    (`basic_auth.py`: `://user:password@`), high-entropy strings in quotes (`high_entropy_strings.py`: base64 charset
//!    above 4.5, hex charset above 3.0 with the penalty for all-digit strings), the private key headers
//!    (`private_key.py`).
//!
//! 3. Own rules, because both sets are made for code and configuration files rather than a person's text, and neither
//!    knows Russian: a password written in prose after a password word in Russian or English («пароль: Qwerty123»,
//!    «password is hunter2», «pwd=…», «PIN 1234»); a payment card number of 13–19 digits, with any spaces, dots or hyphens,
//!    checked by the Luhn algorithm; a long token of high entropy without quotes (detect-secrets looks only at quoted
//!    strings); a Telegram bot token without the word «telegram» near it (gitleaks needs the Latin word nearby); a
//!    private key header without its end (an unfinished paste is still a key; gitleaks needs the whole block).

use std::sync::OnceLock;

use aho_corasick::AhoCorasick;
use regex::Regex;
use regex::bytes::{Regex as BytesRegex, RegexBuilder};
use serde::Deserialize;

const GITLEAKS_TOML: &str = include_str!("../../data/gitleaks/gitleaks.toml");

/// Rules of the bundled gitleaks configuration whose Go regex the Rust regex crate does not compile. Each one is
/// listed with the reason; the test `every_gitleaks_rule_compiles_or_is_listed` keeps the list exact.
pub const GITLEAKS_NOT_COMPILED: &[(&str, &str)] = &[];

/// The text with secrets removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redacted {
    pub text: String,
    /// Number of removed ranges (after merging).
    pub removed: usize,
}

#[derive(Deserialize)]
struct RawConfig {
    allowlist: Option<RawAllowlist>,
    #[serde(default)]
    rules: Vec<RawRule>,
}

#[derive(Deserialize)]
struct RawRule {
    id: String,
    regex: Option<String>,
    #[serde(rename = "secretGroup")]
    secret_group: Option<usize>,
    entropy: Option<f64>,
    #[serde(default)]
    keywords: Vec<String>,
    path: Option<String>,
    #[serde(default)]
    allowlists: Vec<RawAllowlist>,
}

#[derive(Deserialize)]
struct RawAllowlist {
    condition: Option<String>,
    #[serde(rename = "regexTarget")]
    regex_target: Option<String>,
    #[serde(default)]
    regexes: Vec<String>,
    #[serde(default)]
    stopwords: Vec<String>,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    commits: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Secret,
    Match,
    Line,
}

struct Allowlist {
    and: bool,
    target: Target,
    regexes: Vec<BytesRegex>,
    /// Stopwords in one automaton (gitleaks builds a trie too); None without stopwords.
    stopwords: Option<AhoCorasick>,
    /// Paths or commits are listed: they never match a field's text.
    has_paths_or_commits: bool,
}

struct Rule {
    regex: BytesRegex,
    secret_group: usize,
    entropy: f64,
    keywords: Vec<String>,
    allowlists: Vec<Allowlist>,
}

struct Gitleaks {
    rules: Vec<Rule>,
    global: Vec<Allowlist>,
    /// Ids of rules with a regex that did not compile.
    not_compiled: Vec<String>,
    /// Ids of rules that never run on a field: path-only rules and rules whose path does not match the empty path.
    path_only: Vec<String>,
}

/// Go RE2 syntax that the Rust regex crate reads differently, rewritten to the same meaning: a `{` that does not
/// start a repetition is a literal in Go (`{{[^}]+}}`), an error in Rust; inside a class `[` and doubled `-`, `&`,
/// `~` are literals in Go and nesting or set operations in Rust; `]` right after `[` or `[^` is a literal in both,
/// written escaped for clarity.
fn go_to_rust(pattern: &str) -> String {
    let c: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut i = 0;
    let mut in_class = false;
    while i < c.len() {
        let ch = c[i];
        if ch == '\\' {
            out.push(ch);
            if let Some(&n) = c.get(i + 1) {
                out.push(n);
            }
            i += 2;
            continue;
        }
        if in_class {
            if ch == ']' {
                in_class = false;
                out.push(ch);
            } else if ch == '[' && c.get(i + 1) == Some(&':') {
                // POSIX class [:alnum:]: copied up to its closing «:]»
                let end = (i + 2..c.len().saturating_sub(1)).find(|&j| c[j] == ':' && c[j + 1] == ']');
                match end {
                    Some(j) => {
                        out.extend(&c[i..=j + 1]);
                        i = j + 2;
                        continue;
                    }
                    None => out.push_str("\\["),
                }
            } else if ch == '[' {
                out.push_str("\\[");
            } else if matches!(ch, '-' | '&' | '~') && out.ends_with(ch) {
                out.push('\\');
                out.push(ch);
            } else {
                out.push(ch);
            }
            i += 1;
            continue;
        }
        match ch {
            '[' => {
                in_class = true;
                out.push('[');
                i += 1;
                if c.get(i) == Some(&'^') {
                    out.push('^');
                    i += 1;
                }
                if c.get(i) == Some(&']') {
                    out.push_str("\\]");
                    i += 1;
                }
                continue;
            }
            '{' => {
                // a repetition {n}, {n,}, {n,m} is copied; any other brace is a literal
                let close = c[i + 1..].iter().position(|&x| x == '}').map(|p| i + 1 + p);
                let body: Option<String> = close.map(|j| c[i + 1..j].iter().collect());
                let is_rep = body.as_deref().is_some_and(|b| {
                    let mut parts = b.splitn(2, ',');
                    let first = parts.next().unwrap_or("");
                    let second = parts.next();
                    !first.is_empty()
                        && first.chars().all(|d| d.is_ascii_digit())
                        && second.is_none_or(|s| s.chars().all(|d| d.is_ascii_digit()))
                });
                if is_rep {
                    let j = close.expect("a repetition has its brace");
                    out.extend(&c[i..=j]);
                    i = j + 1;
                } else {
                    out.push_str("\\{");
                    i += 1;
                }
                continue;
            }
            '}' => out.push_str("\\}"),
            _ => out.push(ch),
        }
        i += 1;
    }
    out
}

fn go_regex(pattern: &str) -> Result<BytesRegex, regex::Error> {
    RegexBuilder::new(&go_to_rust(pattern)).unicode(false).size_limit(64 << 20).dfa_size_limit(16 << 20).build()
}

fn allowlist(raw: RawAllowlist) -> Option<Allowlist> {
    let target = match raw.regex_target.as_deref() {
        Some("match") => Target::Match,
        Some("line") => Target::Line,
        _ => Target::Secret,
    };
    let regexes = raw.regexes.iter().map(|r| go_regex(r)).collect::<Result<Vec<_>, _>>().ok()?;
    Some(Allowlist {
        and: raw.condition.as_deref().is_some_and(|c| c.eq_ignore_ascii_case("and")),
        target,
        regexes,
        stopwords: (!raw.stopwords.is_empty())
            .then(|| AhoCorasick::new(raw.stopwords.iter().map(|s| s.to_lowercase())))
            .transpose()
            .ok()?,
        has_paths_or_commits: !raw.paths.is_empty() || !raw.commits.is_empty(),
    })
}

fn gitleaks() -> &'static Gitleaks {
    static G: OnceLock<Gitleaks> = OnceLock::new();
    G.get_or_init(|| {
        let raw: RawConfig = toml::from_str(GITLEAKS_TOML).expect("the bundled gitleaks.toml parses");
        let global = raw.allowlist.into_iter().filter_map(allowlist).collect();
        let mut g = Gitleaks { rules: Vec::new(), global, not_compiled: Vec::new(), path_only: Vec::new() };
        for r in raw.rules {
            // gitleaks: a rule with a path runs only on files whose path matches; a field's path is empty
            let path_ok = r.path.as_deref().is_none_or(|p| go_regex(p).is_ok_and(|re| re.is_match(b"")));
            let Some(pattern) = r.regex.filter(|_| path_ok) else {
                g.path_only.push(r.id);
                continue;
            };
            let allowlists: Option<Vec<Allowlist>> = r.allowlists.into_iter().map(allowlist).collect();
            match (go_regex(&pattern), allowlists) {
                (Ok(regex), Some(allowlists)) => g.rules.push(Rule {
                    regex,
                    secret_group: r.secret_group.unwrap_or(0),
                    entropy: r.entropy.unwrap_or(0.0),
                    keywords: r.keywords.iter().map(|k| k.to_lowercase()).collect(),
                    allowlists,
                }),
                _ => g.not_compiled.push(r.id),
            }
        }
        g
    })
}

/// Shannon entropy as gitleaks computes it: counts of distinct characters over the length in bytes.
fn shannon_gitleaks(s: &str) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let mut counts: Vec<(char, usize)> = Vec::new();
    for c in s.chars() {
        match counts.iter_mut().find(|(k, _)| *k == c) {
            Some((_, n)) => *n += 1,
            None => counts.push((c, 1)),
        }
    }
    let len = s.len() as f64;
    counts.iter().map(|&(_, n)| n as f64 / len).map(|p| -p * p.log2()).sum()
}

/// The line of a finding: its text and its start, the key of the cache of line-target allowlist results.
struct Line<'a> {
    text: &'a [u8],
    start: usize,
}

/// Results of allowlist regexes over a whole line, by (allowlist, line start): every finding on a long line asks the
/// same question, and without the cache a 100 KB line with thousands of findings is scanned thousands of times.
type LineCache = std::collections::HashMap<(*const Allowlist, usize), bool>;

fn allowed(lists: &[Allowlist], secret: &str, matched: &[u8], line: &Line, cache: &mut LineCache) -> bool {
    let lower = secret.to_lowercase();
    lists.iter().any(|a| {
        // an AND allowlist with paths or commits needs a path or commit to match; a field has neither
        if a.and && a.has_paths_or_commits {
            return false;
        }
        let regex_ok = match a.target {
            Target::Secret => !secret.is_empty() && a.regexes.iter().any(|r| r.is_match(secret.as_bytes())),
            Target::Match => !matched.is_empty() && a.regexes.iter().any(|r| r.is_match(matched)),
            Target::Line => *cache
                .entry((a as *const Allowlist, line.start))
                .or_insert_with(|| !line.text.is_empty() && a.regexes.iter().any(|r| r.is_match(line.text))),
        };
        let stop_ok = !lower.is_empty() && a.stopwords.as_ref().is_some_and(|ac| ac.is_match(&lower));
        if a.and {
            (a.regexes.is_empty() || regex_ok) && (a.stopwords.is_none() || stop_ok)
        } else {
            regex_ok || stop_ok
        }
    })
}

/// Byte ranges of gitleaks findings in `scan` (a text of the same length as the original, see the module comment).
fn gitleaks_ranges(scan: &str, lower: &str, out: &mut Vec<(usize, usize)>) {
    let g = gitleaks();
    let bytes = scan.as_bytes();
    // line feeds found once: the line of each finding by binary search, not by a walk over a long line
    let feeds: Vec<usize> = bytes.iter().enumerate().filter(|&(_, &b)| b == b'\n').map(|(i, _)| i).collect();
    let mut cache = LineCache::new();
    for rule in &g.rules {
        if !rule.keywords.is_empty() && !rule.keywords.iter().any(|k| lower.contains(k.as_str())) {
            continue;
        }
        for m in rule.regex.find_iter(bytes) {
            let raw = &bytes[m.start()..m.end()];
            let lead = raw.iter().take_while(|&&b| b == b'\n').count();
            let trail = raw[lead..].iter().rev().take_while(|&&b| b == b'\n').count();
            let (start, end) = (m.start() + lead, m.end() - trail);
            if start >= end {
                continue;
            }
            let matched = &bytes[start..end];
            let mut secret = matched;
            if let Some(caps) = rule.regex.captures(matched).filter(|c| c.len() >= 2) {
                if rule.secret_group > 0 {
                    match caps.get(rule.secret_group) {
                        Some(g) => secret = g.as_bytes(),
                        None if caps.len() <= rule.secret_group => continue,
                        None => secret = b"",
                    }
                } else if let Some(g) = (1..caps.len()).filter_map(|i| caps.get(i)).find(|g| !g.is_empty()) {
                    secret = g.as_bytes();
                }
            }
            let secret = String::from_utf8_lossy(secret);
            if rule.entropy != 0.0 && shannon_gitleaks(&secret) <= rule.entropy {
                continue;
            }
            let before = feeds.partition_point(|&p| p < start);
            let line_start = if before == 0 { 0 } else { feeds[before - 1] + 1 };
            let line_end = feeds.get(feeds.partition_point(|&p| p < end)).copied().unwrap_or(bytes.len());
            let line = Line { text: &bytes[line_start..line_end], start: line_start };
            if allowed(&g.global, &secret, matched, &line, &mut cache) || allowed(&rule.allowlists, &secret, matched, &line, &mut cache) {
                continue;
            }
            out.push((start, end));
        }
    }
}

/// The copy of the text the gitleaks rules run over a second time: every non-ASCII character becomes spaces of its
/// byte length (a token glued to Cyrillic, «sk_live_…спасибо», then ends where the rules expect a space, and a
/// non-breaking space is a space), then ASCII closing punctuation before a space or the end becomes a space. Byte
/// offsets stay those of the text; the copy is ASCII.
fn prose_copy(text: &str) -> String {
    const CLOSING: &[u8] = b".,!?)]}>:;";
    let mut out: Vec<u8> = text.bytes().map(|b| if b.is_ascii() { b } else { b' ' }).collect();
    let mut blank_next = true;
    for b in out.iter_mut().rev() {
        if blank_next && CLOSING.contains(b) {
            *b = b' ';
        }
        blank_next = b.is_ascii_whitespace();
    }
    String::from_utf8(out).expect("only ASCII bytes are left")
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("own secret patterns compile")
}

struct Own {
    basic_auth: Regex,
    quoted: [Regex; 2],
    private_key: Regex,
    putty: Regex,
    telegram: Regex,
    password_word: Regex,
    pass_word: Regex,
    pin_word: Regex,
}

fn own() -> &'static Own {
    static O: OnceLock<Own> = OnceLock::new();
    O.get_or_init(|| {
        // detect-secrets basic_auth.py: RFC 3986 reserved and sub-delimiter characters are not part of user or password
        let not = r#"[^:/?#\[\]@!$&'()*+,;=\s]"#;
        // detect-secrets high_entropy_strings.py: base64 (with url-safe) and hex charsets inside matching quotes
        let charset = r"[A-Za-z0-9+/\-_=]";
        Own {
            basic_auth: re(&format!("://{not}+:({not}+)@")),
            quoted: [re(&format!("\"({charset}+)\"")), re(&format!("'({charset}+)'"))],
            // gitleaks private-key header; the end is optional (own rule) and the body is anything up to it
            private_key: re(
                r"(?i)-----BEGIN[ A-Z0-9_-]{0,100}PRIVATE KEY(?: BLOCK)?-----(?s:.*?)(?:-----END[ A-Z0-9_-]{0,100}PRIVATE KEY(?: BLOCK)?-----|\z)",
            ),
            // detect-secrets private_key.py: PuTTY key files
            putty: re(r"PuTTY-User-Key-File-[0-9]+:(?s:.*?)(?:Private-MAC: *[0-9a-fA-F]+|\z)"),
            // the token part of gitleaks telegram-bot-api-token without the keyword context
            telegram: re(r"\b[0-9]{5,16}:A[A-Za-z0-9_\-]{34}\b"),
            password_word: re(
                r"(?i)\b(?:password|passwd|passphrase|passcode|pwd|пароль|пароля|паролю|паролем|пароле|пасворд)\b",
            ),
            pass_word: re(r"(?i)\bpass[ \t]*([:=：])"),
            pin_word: re(r"(?i)\b(?:pin[ \-]?code|pin|пин[ \-]?код|пин|cvv2?|cvc2?)\b"),
        }
    })
}

/// detect-secrets: entropy over the characters of the charset.
fn shannon_charset(s: &str, charset: &str) -> f64 {
    let len = s.chars().count() as f64;
    if len == 0.0 {
        return 0.0;
    }
    charset
        .chars()
        .map(|c| s.chars().filter(|&x| x == c).count() as f64 / len)
        .filter(|&p| p > 0.0)
        .map(|p| -p * p.log2())
        .sum()
}

const BASE64_CHARSET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/\\-_=";
const HEX_CHARSET: &str = "0123456789abcdefABCDEF";
/// detect-secrets thresholds.
const BASE64_LIMIT: f64 = 4.5;
const HEX_LIMIT: f64 = 3.0;

/// detect-secrets `HexHighEntropyString.calculate_shannon_entropy`: all-digit strings get a penalty.
fn hex_entropy(s: &str) -> f64 {
    let e = shannon_charset(s, HEX_CHARSET);
    let n = s.chars().count();
    if n > 1 && s.chars().all(|c| c.is_ascii_digit()) { e - 1.2 / (n as f64).log2() } else { e }
}

fn quoted_secret(s: &str) -> bool {
    let is_hex = s.chars().all(|c| c.is_ascii_hexdigit());
    shannon_charset(s, BASE64_CHARSET) > BASE64_LIMIT || (is_hex && hex_entropy(s) > HEX_LIMIT)
}

/// Own: shortest unquoted token checked for randomness. 24 characters: below it random tokens and ordinary product
/// names, versions and slugs overlap in entropy (a random 24-character token has a median of 4.25, 5 % of them are
/// below 4.0; `MyProjectName2024Final` has 4.19 at 22 characters).
pub const TOKEN_MIN_CHARS: usize = 24;
/// Own: entropy threshold of an unquoted base64-like token with upper case, lower case and digits.
pub const TOKEN_MIN_ENTROPY: f64 = 4.0;
/// Own: shortest unquoted hex token (an MD5-length key); shorter hex runs are hashes of commits and colours.
pub const HEX_TOKEN_MIN_CHARS: usize = 32;

const TRIM: &[char] = &['.', ',', ';', ':', '!', '?', '(', ')', '[', ']', '{', '}', '<', '>', '"', '\'', '«', '»', '“', '”', '…'];

fn random_token(t: &str) -> bool {
    let n = t.chars().count();
    if n < TOKEN_MIN_CHARS || !t.chars().all(|c| c.is_ascii_alphanumeric() || "+/-_=".contains(c)) {
        return false;
    }
    let digit = t.chars().any(|c| c.is_ascii_digit());
    let upper = t.chars().any(|c| c.is_ascii_uppercase());
    let lower = t.chars().any(|c| c.is_ascii_lowercase());
    let hex = t.chars().all(|c| c.is_ascii_hexdigit());
    if hex && n >= HEX_TOKEN_MIN_CHARS && digit && t.chars().any(|c| c.is_ascii_alphabetic()) {
        return hex_entropy(t) > HEX_LIMIT;
    }
    digit && upper && lower && shannon_charset(t, BASE64_CHARSET) >= TOKEN_MIN_ENTROPY
}

/// Luhn check over the digits.
fn luhn(digits: &[u8]) -> bool {
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &d)| {
            let d = u32::from(d);
            if i % 2 == 1 {
                let x = d * 2;
                if x > 9 { x - 9 } else { x }
            } else {
                d
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

/// A run of 1–2 characters between digit groups of a card: any space (also non-breaking and thin), `.` or `-`.
fn card_separator(c: char) -> bool {
    c.is_whitespace() || c == '.' || c == '-'
}

/// Card numbers: groups of 3–6 digits joined by 1–2 spaces (any Unicode space), dots or hyphens (4-4-4-4, 4-6-5,
/// 4-4-4-4-3), or one run of 13–19 digits; 13–19 digits in all; Luhn. The only boundary is «no digit next to it»: a
/// number glued to letters («картa4892…») is still a card. Groups of one or two digits (phones, dates) never join one.
fn card_ranges(text: &str, out: &mut Vec<(usize, usize)>) {
    // groups of ASCII digits: (start, end, digits), and whether each is joined to the next by a separator
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut groups: Vec<(usize, usize, usize)> = Vec::new();
    let mut joined: Vec<bool> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].1.is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && chars[i].1.is_ascii_digit() {
            i += 1;
        }
        let end = chars.get(i).map_or(text.len(), |&(b, _)| b);
        groups.push((chars[start].0, end, i - start));
        let mut j = i;
        while j < chars.len() && j - i < 3 && card_separator(chars[j].1) {
            j += 1;
        }
        joined.push((1..=2).contains(&(j - i)) && chars.get(j).is_some_and(|&(_, c)| c.is_ascii_digit()));
    }
    let digits_of = |a: usize, b: usize| -> Vec<u8> {
        groups[a..=b].iter().flat_map(|&(s, e, _)| text[s..e].bytes().map(|d| d - b'0')).collect()
    };
    let mut i = 0;
    while i < groups.len() {
        let mut found = None;
        let mut total = 0;
        for j in i..groups.len() {
            if j > i && !joined[j - 1] {
                break;
            }
            total += groups[j].2;
            if total > 19 {
                break;
            }
            let ok_groups = j == i || groups[i..=j].iter().all(|g| (3..=6).contains(&g.2));
            if ok_groups && total >= 13 && luhn(&digits_of(i, j)) {
                found = Some(j);
            }
        }
        match found {
            Some(j) => {
                out.push((groups[i].0, groups[j].1));
                i = j + 1;
            }
            None => i += 1,
        }
    }
}

/// Words that open a description of the password: «пароль от вайфая X», «password for gmail is X».
const DESCRIPTION_START: &[&str] = &[
    "от", "для", "к", "ко", "на", "в", "во", "с", "со", "у", "из", "по", "for", "to", "of", "on", "at", "in", "from",
];
/// Words between a password word and the password: «password is X», «пароль — это X».
const CONNECTOR_WORDS: &[&str] = &["is", "was", "это", "будет", "равен", "равно"];
/// Punctuation between a password word and the password: «пароль: X», «pwd=X», «пароль — X».
const CONNECTOR_MARKS: &[&str] = &[":", "=", "：", "—", "–", "-", "=>", "->", "→"];
/// How many words of a description are skipped to reach the password.
const DESCRIPTION_WORDS: usize = 3;

fn bare(token: &str) -> &str {
    token.trim_matches(TRIM)
}

fn is_connector(token: &str) -> bool {
    let lower = token.to_lowercase();
    CONNECTOR_MARKS.contains(&token) || CONNECTOR_WORDS.contains(&bare(&lower))
}

/// «почты:», «gmail=»: a description word that ends in the separator.
fn ends_in_connector(token: &str) -> bool {
    token.chars().count() > 1 && token.ends_with([':', '=', '：'])
}

/// Without an explicit separator only a word that looks like a password is cut, so «Your password must contain» and
/// «Введите пароль ещё раз» stay. It looks like one when it has at least 4 characters and a digit, or both upper and
/// lower case, or a character that is not a letter or digit, or Latin letters after a Cyrillic password word
/// («мой пароль qwerty»). With `digits`, a PIN: 3–12 digits.
fn looks_like_password(token: &str, cyrillic: bool, digits: bool) -> bool {
    let v = bare(token);
    let n = v.chars().count();
    if digits {
        return (3..=12).contains(&n) && v.chars().all(|c| c.is_ascii_digit());
    }
    n >= 4
        && (v.chars().any(|c| c.is_ascii_digit())
            || (v.chars().any(char::is_uppercase) && v.chars().any(char::is_lowercase))
            || v.chars().any(|c| !c.is_alphanumeric())
            || (cyrillic && v.chars().any(|c| c.is_ascii_alphabetic())))
}

/// The value after a password word that ends at byte `end`: the range of the value token, or None.
fn value_after(text: &str, end: usize, cyrillic: bool, digits: bool) -> Option<(usize, usize)> {
    let rest = &text[end..];
    // a word glued to the password word is a compound («password-protected»), not a value
    if rest.chars().next().is_some_and(|c| c.is_alphanumeric() || c == '-' || c == '_') {
        return None;
    }
    // a separator glued to the word: «pwd=x», «пароль:x»
    let glued = rest.starts_with([':', '=', '：']);
    let mut tokens: Vec<(usize, usize)> = Vec::new();
    let mut pos = end;
    for t in rest.split_inclusive(char::is_whitespace) {
        let word = t.trim_end_matches(char::is_whitespace);
        let lead = if glued && tokens.is_empty() && pos == end { word.len() - word.trim_start_matches([':', '=', '：']).len() } else { 0 };
        if word.len() > lead {
            tokens.push((pos + lead, pos + word.len()));
        }
        pos += t.len();
        if tokens.len() >= DESCRIPTION_WORDS + 4 {
            break;
        }
    }
    let token = |k: usize| tokens.get(k).map(|&(a, b)| &text[a..b]);
    // the value after explicit separators at `k`, whatever it looks like (PINs still digits only)
    let after_connectors = |mut k: usize| {
        while token(k).is_some_and(is_connector) {
            k += 1;
        }
        tokens.get(k).copied().filter(|&(a, b)| !digits || looks_like_password(&text[a..b], cyrillic, true))
    };
    if glued {
        return after_connectors(0);
    }
    let first = token(0)?;
    if is_connector(first) {
        return after_connectors(0);
    }
    if ends_in_connector(first) {
        return after_connectors(1);
    }
    if looks_like_password(first, cyrillic, digits) {
        return tokens.first().copied();
    }
    if !DESCRIPTION_START.contains(&bare(&first.to_lowercase())) {
        return None;
    }
    for k in 1..=DESCRIPTION_WORDS {
        let t = token(k)?;
        if is_connector(t) {
            return after_connectors(k);
        }
        if ends_in_connector(t) {
            return after_connectors(k + 1);
        }
        if looks_like_password(t, cyrillic, digits) {
            return tokens.get(k).copied();
        }
        if t.ends_with(['.', ',', '!', '?', ';']) {
            return None;
        }
    }
    None
}

fn prose_password_ranges(text: &str, out: &mut Vec<(usize, usize)>) {
    let o = own();
    for m in o.password_word.find_iter(text) {
        let cyrillic = m.as_str().chars().any(|c| ('\u{400}'..='\u{4ff}').contains(&c));
        out.extend(value_after(text, m.end(), cyrillic, false));
    }
    for m in o.pass_word.captures_iter(text) {
        // «pass» alone is a common English word: only with «:» or «=» right after it
        let sep = m.get(1).expect("group 1 exists");
        out.extend(value_after(text, sep.start(), false, false));
    }
    for m in o.pin_word.find_iter(text) {
        out.extend(value_after(text, m.end(), false, true));
    }
}

/// Own rules and detect-secrets. The ASCII-shaped ones (Telegram token, unquoted random token) run over `prose`
/// ([`prose_copy`]), so a token glued to Cyrillic or followed by a non-breaking space is still a whole token.
fn own_ranges(text: &str, prose: &str, out: &mut Vec<(usize, usize)>) {
    let o = own();
    out.extend(o.basic_auth.find_iter(text).map(|m| (m.start(), m.end())));
    for q in &o.quoted {
        for c in q.captures_iter(text) {
            let g = c.get(1).expect("group 1 exists");
            if quoted_secret(g.as_str()) {
                out.push((g.start(), g.end()));
            }
        }
    }
    out.extend(o.private_key.find_iter(text).map(|m| (m.start(), m.end())));
    out.extend(o.putty.find_iter(text).map(|m| (m.start(), m.end())));
    out.extend(o.telegram.find_iter(prose).map(|m| (m.start(), m.end())));
    card_ranges(text, out);
    prose_password_ranges(text, out);
    let mut pos = 0;
    for t in prose.split_inclusive(char::is_whitespace) {
        let word = t.trim_end();
        let inner = word.trim_matches(TRIM);
        if random_token(inner) {
            let start = pos + (word.len() - word.trim_start_matches(TRIM).len());
            out.push((start, start + inner.len()));
        }
        pos += t.len();
    }
}

/// Whitespace characters of a text as byte ranges, to widen ranges to token edges by binary search.
struct Spaces(Vec<(usize, usize)>);

impl Spaces {
    fn of(text: &str) -> Spaces {
        Spaces(text.char_indices().filter(|(_, c)| c.is_whitespace()).map(|(i, c)| (i, i + c.len_utf8())).collect())
    }

    /// Widens a byte range to the edges of the non-space tokens it touches.
    fn widen(&self, len: usize, (a, b): (usize, usize)) -> (usize, usize) {
        let before = self.0.partition_point(|&(s, _)| s < a);
        let start = if before == 0 { 0 } else { self.0[before - 1].1 };
        let after = self.0.partition_point(|&(s, _)| s < b);
        let end = self.0.get(after).map_or(len, |&(s, _)| s);
        (start.min(a), end.max(b))
    }
}

fn floor_boundary(text: &str, mut i: usize) -> usize {
    while !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn ceil_boundary(text: &str, mut i: usize) -> usize {
    while !text.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// Compiles the rules now, so the first [`redact`] does not pay for it. The runtime calls it on a thread of its own at
/// start: the clipboard and the screen text are filtered in the loop that takes the keys.
pub fn prepare() {
    gitleaks();
    own();
}

/// Removes every secret found in `text` (the whole text of a field, before any cut).
pub fn redact(text: &str) -> Redacted {
    let lower = text.to_lowercase();
    let mut ranges = Vec::new();
    gitleaks_ranges(text, &lower, &mut ranges);
    let prose = prose_copy(text);
    if prose != text {
        gitleaks_ranges(&prose, &lower, &mut ranges);
    }
    own_ranges(text, &prose, &mut ranges);
    let spaces = Spaces::of(text);
    let mut ranges: Vec<(usize, usize)> = ranges
        .into_iter()
        .map(|(a, b)| spaces.widen(text.len(), (floor_boundary(text, a), ceil_boundary(text, b))))
        .collect();
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (a, b) in ranges {
        match merged.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    for &(a, b) in &merged {
        out.push_str(&text[pos..a]);
        pos = b;
        // one space or tab after the cut goes too, when the cut starts a line or follows a space: no double spaces
        if (out.is_empty() || out.ends_with(char::is_whitespace))
            && let Some(c) = text[pos..].chars().next().filter(|c| *c == ' ' || *c == '\t')
        {
            pos += c.len_utf8();
        }
    }
    out.push_str(&text[pos..]);
    Redacted { text: out, removed: merged.len() }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A gitleaks rule matches `text` (both passes, as [`redact`] runs them).
    pub(crate) fn gitleaks_finds(text: &str) -> bool {
        let mut v = Vec::new();
        let lower = text.to_lowercase();
        gitleaks_ranges(text, &lower, &mut v);
        gitleaks_ranges(&prose_copy(text), &lower, &mut v);
        !v.is_empty()
    }

    #[test]
    fn every_gitleaks_rule_compiles_or_is_listed() {
        let g = gitleaks();
        let listed: Vec<&str> = GITLEAKS_NOT_COMPILED.iter().map(|(id, _)| *id).collect();
        assert_eq!(g.not_compiled, listed, "rules whose regex does not compile");
        // the configuration of v8.30.1 has 222 rules; 221 with a regex
        assert_eq!(g.rules.len() + g.not_compiled.len() + g.path_only.len(), 222);
        // rules limited to file paths, which a field does not have
        assert_eq!(g.path_only, ["freemius-secret-key", "hashicorp-tf-password", "kubernetes-secret-yaml", "nuget-config-password", "pkcs12-file"]);
        assert_eq!(g.global.len(), 1);
    }

    #[test]
    fn go_syntax_is_rewritten_to_the_same_meaning() {
        assert_eq!(go_to_rust(r"\$?{{[^}]+}}"), r"\$?\{\{[^}]+\}\}");
        assert_eq!(go_to_rust(r"import[ \t]+{[ \t\w,]+}"), r"import[ \t]+\{[ \t\w,]+\}");
        assert_eq!(go_to_rust(r"[^:]+:\[[^]]+]"), r"[^:]+:\[[^\]]+]");
        assert_eq!(go_to_rust(r"a{2,}b{3}c{1,4}"), r"a{2,}b{3}c{1,4}");
        assert_eq!(go_to_rust(r"[[:alnum:]_]{4}"), r"[[:alnum:]_]{4}");
        assert_eq!(go_to_rust(r"[\s\S--x]"), r"[\s\S-\-x]");
        let re = go_regex(r"\$?{{[^}]+}}").expect("compiles");
        assert!(re.is_match(b"${{ secrets.X }}"));
        assert!(go_regex(r"[^:]+:\[[^]]+]").expect("compiles").is_match(b"user:[pass]"));
    }

    #[test]
    fn gitleaks_entropy_is_over_bytes() {
        assert_eq!(shannon_gitleaks(""), 0.0);
        assert_eq!(shannon_gitleaks("aaaa"), 0.0);
        assert!((shannon_gitleaks("abcd") - 2.0).abs() < 1e-9);
        // two distinct two-byte characters over four bytes, as Go computes it
        assert!((shannon_gitleaks("яю") - 1.0).abs() < 1e-9);
    }

    #[test]
    fn luhn_and_hex_penalty() {
        assert!(luhn(&[4, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]));
        assert!(!luhn(&[4, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2]));
        // detect-secrets: an all-digit string loses 1.2 / log2(len)
        let plain = shannon_charset("0123456789", HEX_CHARSET);
        assert!((hex_entropy("0123456789") - (plain - 1.2 / 10f64.log2())).abs() < 1e-9);
    }

    #[test]
    fn prose_copy_keeps_byte_offsets() {
        assert_eq!(prose_copy("key ghp_x. Next, (a) x..y"), "key ghp_x  Next  (a  x..y");
        // every non-ASCII character becomes spaces of its byte length; closing marks before them go too
        let s = "ключ sk_live_x.спасибо\u{a0}ok";
        let p = prose_copy(s);
        assert_eq!(p.len(), s.len());
        assert_eq!(p, format!("{}sk_live_x{}ok", " ".repeat(9), " ".repeat(1 + 14 + 2)));
    }
}
