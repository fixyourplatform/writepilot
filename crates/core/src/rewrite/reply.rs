//! Cleaning of the model's Rewrite reply: what is left when the model wraps its variant or keeps
//! writing after it.
//!
//! A small local model does not always answer with the bare text. In a test run Gemma 3 1B repeated the JSON object it
//! was given (`{"source_text":"…","source_text":"…",…`) for 30 s without ending its turn. [`Reply`] takes the reply
//! piece by piece and gives the clean variant piece by piece:
//! - a JSON object with one string field, a label (`<text>…</text>`), a markdown fence or quotes around the whole
//!   answer are removed;
//! - an introduction such as «Here is the rewritten text:» or «Вот переписанный текст:» is removed;
//! - the variant ends where a second one starts (the next field of the object, text after the closing label, fence or
//!   quote, a line «Option 2», «Вариант 2», «Alternatively» …): [`Piece::complete`] says the caller may stop the model.
//!
//! The source text protects itself: a quote, a label or an introduction that the source starts with is the user's own
//! text and stays, and a heading word that occurs in the source never ends the variant. The pieces only ever add to
//! what was given, because the window shows their sum: anything that may still turn out to be a wrapper or the start
//! of a second variant is held back until the next piece decides it.

use std::cell::RefCell;

use super::{Action, LABEL_GUARD, starts_with_label};

/// Quotes that may wrap the whole answer, with their closing pair. The single quote is not one of them: it is also
/// the apostrophe.
const QUOTES: [(char, char); 4] = [('"', '"'), ('“', '”'), ('«', '»'), ('„', '“')];

/// Labels a model may put its answer in (ours and the usual ones).
const ANSWER_LABELS: [&str; 8] = ["text", "rewritten_text", "rewritten", "rewrite", "result", "output", "answer", "variant"];

/// Words an introduction is made of (lower case, whole words): «Sure! Here is the rewritten text:» consists of them
/// only, «Corrected the bug:» does not.
const INTRO_VOCAB: [&str; 62] = [
    "here", "is", "are", "s", "the", "a", "an", "your", "my", "sure", "certainly", "okay", "ok", "of", "course", "rewritten", "revised",
    "improved", "edited", "corrected", "polished", "refined", "updated", "better", "clearer", "cleaner", "shorter", "longer", "final",
    "new", "more", "another", "second", "alternative", "text", "version", "variant", "option", "rewrite", "result", "answer", "output",
    "1", "2", "вот", "ваш", "ваша", "конечно", "хорошо", "переписанный", "исправленный", "улучшенный", "отредактированный", "новый",
    "итоговый", "переписанная", "исправленная", "улучшенная", "текст", "вариант", "версия", "результат",
];

/// Words that name the answer: an introduction has one of them (lower case, whole words).
const ANSWER_NOUNS: [&str; 12] = ["text", "version", "variant", "option", "rewrite", "result", "answer", "output", "текст", "вариант", "версия", "результат"];

/// First words of an introduction that cannot be the start of the user's text: only after them may the variant
/// continue on the line of the introduction («Here's the rewritten text: This …»).
const POINTERS: [&str; 9] = ["here", "sure", "certainly", "okay", "ok", "вот", "конечно", "хорошо", "of"];

/// Words and phrases that start a second variant (lower case, whole words), when a number or a colon follows them
/// (possibly after a word of [`ANSWER_NOUNS`]): «Option 2», «Alternatively:», «Another version:», «Вариант 2:».
const SECOND_STARTS: [&str; 19] = [
    "option", "variant", "version", "alternative", "alternatively", "another", "or", "here is another", "here's another", "rewrite",
    "вариант", "другой вариант", "ещё вариант", "еще вариант", "или", "альтернатива", "альтернативно", "вот ещё", "вот еще",
];

/// Lines shorter than this that may still become the start of a second variant are held back.
const HOLD_LINE_CHARS: usize = 40;
/// An introduction is a short first line.
const INTRO_MAX_CHARS: usize = 120;

/// What one more piece of the reply gave.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Piece {
    /// New text of the clean variant (possibly empty): it continues what was given before.
    pub text: String,
    /// The variant is complete: a second one started (or the reply ended). Later pieces are ignored.
    pub complete: bool,
}

/// The reply of one Rewrite, cleaned as it comes.
#[derive(Debug, Clone, Default)]
pub struct Reply {
    source: String,
    source_lower: String,
    /// The words of [`SECOND_STARTS`] the source does not contain: only they may start a second variant.
    seconds: Vec<&'static str>,
    /// Translated structural headings no longer share their words with the source.
    translation: bool,
    /// The source has spaces or tabs at the end of a line: the variant's line ends stay as the model wrote them.
    keeps_line_ends: bool,
    raw: String,
    given: String,
    complete: bool,
    /// Text whose complete lines were all checked and none starts a second variant: the next scan checks only the
    /// lines after it, so the work of one piece does not grow with the length of the reply.
    checked: RefCell<String>,
    #[cfg(test)]
    lines_checked: std::cell::Cell<usize>,
}

impl Reply {
    /// A reply to the rewrite of `source` (the captured text, not the labelled message).
    pub fn new(source: &str) -> Reply {
        let source_lower = source.to_lowercase();
        let seconds = SECOND_STARTS.iter().copied().filter(|h| !source_lower.contains(h)).collect();
        // only lines that end with a line break: a space at the end of the selection is not a line end (the end of the
        // text is trimmed anyway), and taken as one it let the model's two spaces through
        let mut lines = source.split('\n');
        lines.next_back();
        let keeps_line_ends = lines.any(|l| l.trim_end_matches('\r').ends_with([' ', '\t']));
        Reply { source: source.trim().to_string(), source_lower, seconds, keeps_line_ends, ..Reply::default() }
    }

    /// Translate keeps natural-language headings even when their words are absent in the source language. Explicit
    /// JSON/tag/fence/quote wrappers are still removed; source-word heuristics cannot safely detect a second version.
    pub fn for_action(source: &str, action: &Action) -> Reply {
        let mut reply = Self::new(source);
        if matches!(action, Action::Translate(_)) {
            reply.translation = true;
            reply.seconds.clear();
        }
        reply
    }

    /// Adds a piece of the model's reply and gives the new clean text.
    pub fn push(&mut self, piece: &str) -> Piece {
        if self.complete {
            return Piece { text: String::new(), complete: true };
        }
        self.raw.push_str(piece);
        let scan = self.scan(false);
        if scan.complete {
            return self.finish(None);
        }
        Piece { text: self.give(scan.text), complete: false }
    }

    /// The reply ended: gives what was held back. `whole` is the whole reply when the source of the pieces reports it
    /// (the engine's and the cloud's ending); it replaces the pieces seen, unless the variant was already complete.
    pub fn finish(&mut self, whole: Option<&str>) -> Piece {
        if let Some(w) = whole
            && !self.complete
        {
            self.raw = w.to_string();
        }
        let text = if self.complete { String::new() } else { self.give(self.scan(true).text) };
        self.complete = true;
        Piece { text, complete: true }
    }

    /// The clean variant given so far (all of it after [`Reply::finish`]).
    pub fn text(&self) -> &str {
        &self.given
    }

    /// Whether the variant is complete.
    pub fn is_complete(&self) -> bool {
        self.complete
    }

    /// Moves to `text` when it continues what was given and returns the new part; otherwise gives nothing (the window
    /// already shows the pieces given).
    fn give(&mut self, text: String) -> String {
        match text.strip_prefix(self.given.as_str()) {
            Some(rest) if !rest.is_empty() => {
                let rest = rest.to_string();
                self.given = text;
                rest
            }
            _ => String::new(),
        }
    }

    fn scan(&self, last: bool) -> Scan {
        let mut s = self.raw.trim_start();
        let mut fenced = false;
        // an introduction and a fence, in either order
        for _ in 0..2 {
            if !last && !s.is_empty() && "```".starts_with(s) && !self.source.starts_with('`') {
                return Scan::pending();
            }
            if let Some(rest) = s.strip_prefix("```") {
                if self.source.starts_with("```") {
                    break;
                }
                match rest.find('\n') {
                    Some(nl) => {
                        s = rest[nl + 1..].trim_start();
                        fenced = true;
                    }
                    None if last => return Scan::default(),
                    None => return Scan::pending(),
                }
                continue;
            }
            match self.intro(s, last) {
                Intro::Pending => return Scan::pending(),
                Intro::Skip(n) => s = s[n..].trim_start(),
                Intro::None => break,
            }
        }
        if s.is_empty() {
            return Scan::pending();
        }
        let wrapped = match self.json(s, last) {
            Wrap::Pending => return Scan::pending(),
            Wrap::Found(scan) => Some(scan),
            Wrap::None => match self.label(s, last) {
                Wrap::Pending => return Scan::pending(),
                Wrap::Found(scan) => Some(scan),
                Wrap::None => match self.quoted(s) {
                    Wrap::Pending => return Scan::pending(),
                    Wrap::Found(scan) => Some(scan),
                    Wrap::None => None,
                },
            },
        };
        let mut scan = wrapped.unwrap_or_else(|| Scan { text: s.to_string(), complete: false });
        if fenced {
            if let Some(end) = scan.text.find("```") {
                scan.complete |= !scan.text[end + 3..].trim().is_empty();
                scan.text.truncate(end);
            } else if !last {
                hold_partial(&mut scan.text, "```");
            }
        }
        self.cut_second(&mut scan, last);
        if !last && !scan.complete {
            if !self.source.ends_with(['"', '}']) {
                // a quote or a brace at the end may be the end of a wrapper not recognized yet
                let t = scan.text.trim_end().trim_end_matches(['"', '}']).len();
                scan.text.truncate(t);
            }
            if let Some(i) = scan.text.rfind(LABEL_GUARD)
                && scan.text.len() - i < 24
            {
                scan.text.truncate(i);
            }
        }
        if last && !self.source.ends_with("\"}") {
            let t = scan.text.trim_end().trim_end_matches("\"}").len();
            scan.text.truncate(t);
        }
        scan.text = self.restore_labels(scan.text.trim()).trim_end().to_string();
        if !self.keeps_line_ends {
            scan.text = without_line_end_spaces(&scan.text);
        }
        scan
    }

    /// An introduction line at the start of `s`: the bytes to skip. It is a first line whose part before a colon
    /// is a known formula ([`formula`]); the variant may follow on the same line only after a formula that starts
    /// with a pointer («Here's the rewritten text: This …»), else the colon ends the line. A heading without a colon
    /// is not removed: it may be the user's own.
    fn intro(&self, s: &str, last: bool) -> Intro {
        // In a translation even "Here is the new text" may be the translated source heading. Its words cannot be
        // compared to the source language, so only explicit wrappers are safe to strip.
        if self.translation {
            return Intro::None;
        }
        let line_end = s.find('\n');
        let line = &s[..line_end.unwrap_or(s.len())];
        let lower = line.trim_start_matches(['*', '#', ' ']).to_lowercase();
        let first_word = lower.split(|c: char| !c.is_alphanumeric()).find(|w| !w.is_empty()).unwrap_or("");
        if !first_word.is_empty() && self.source_lower.trim_start().starts_with(first_word) {
            return Intro::None;
        }
        let Some(colon) = line.find(':').filter(|c| line[..*c].chars().count() <= INTRO_MAX_CHARS) else {
            let open = !last && line_end.is_none() && line.chars().count() <= INTRO_MAX_CHARS;
            return if open && formula(&lower, true).is_some() { Intro::Pending } else { Intro::None };
        };
        let Some(pointer) = formula(&line[..colon].to_lowercase(), false) else {
            return Intro::None;
        };
        let after = &line[colon + 1..];
        let marks = after.len() - after.trim_start_matches(['*', ' ']).len();
        let skip = Intro::Skip(colon + 1 + marks);
        if pointer {
            return skip;
        }
        match (after[marks..].trim().is_empty(), line_end.is_some() || last) {
            (true, true) => skip,
            (true, false) => Intro::Pending,
            (false, _) => Intro::None,
        }
    }

    /// `{"key": "…"}` with one string field (or the field alone).
    fn json(&self, s: &str, last: bool) -> Wrap {
        if self.source.starts_with(['{', '"']) {
            return Wrap::None;
        }
        let mut c = Cursor { s, i: 0 };
        let brace = c.eat('{');
        c.space();
        if c.end() {
            return if brace && !last { Wrap::Pending } else { Wrap::None };
        }
        if !c.eat('"') {
            return Wrap::None;
        }
        let key_start = c.i;
        while c.peek().is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_') {
            c.i += 1;
        }
        let key = &s[key_start..c.i];
        if c.end() {
            return if !last && key.len() < 40 && (brace || !key.is_empty()) { Wrap::Pending } else { Wrap::None };
        }
        if key.is_empty() || !c.eat('"') {
            return Wrap::None;
        }
        if !brace && !key.contains('_') && !ANSWER_LABELS.contains(&key) {
            return Wrap::None;
        }
        c.space();
        if c.end() {
            return if last { Wrap::None } else { Wrap::Pending };
        }
        if !c.eat(':') {
            return Wrap::None;
        }
        c.space();
        if c.end() {
            return if last { Wrap::None } else { Wrap::Pending };
        }
        if !c.eat('"') {
            return Wrap::None;
        }
        let (text, end) = json_string(&s[c.i..]);
        let complete = end.is_some_and(|e| {
            let rest = s[c.i + e..].trim_start();
            match rest.strip_prefix('}') {
                Some(after) => !after.trim().is_empty(),
                None => !rest.is_empty(),
            }
        });
        Wrap::Found(Scan { text, complete })
    }

    /// `<text>…</text>` or another answer label.
    fn label(&self, s: &str, last: bool) -> Wrap {
        if self.source.starts_with('<') {
            return Wrap::None;
        }
        let Some(rest) = s.strip_prefix('<') else {
            return Wrap::None;
        };
        let name_len = rest.find(|c: char| !(c.is_ascii_alphabetic() || c == '_')).unwrap_or(rest.len());
        let name = rest[..name_len].to_ascii_lowercase();
        if name_len == rest.len() {
            let possible = ANSWER_LABELS.iter().any(|l| l.starts_with(name.as_str()));
            return if !last && possible && rest.len() < 20 { Wrap::Pending } else { Wrap::None };
        }
        if !ANSWER_LABELS.contains(&name.as_str()) || !rest[name_len..].starts_with('>') {
            return Wrap::None;
        }
        let body = &rest[name_len + 1..];
        let close = format!("</{name}>");
        let lower = body.to_ascii_lowercase();
        let mut scan = match lower.find(&close) {
            Some(end) => Scan { text: body[..end].to_string(), complete: !body[end + close.len()..].trim().is_empty() },
            None => Scan { text: body.to_string(), complete: false },
        };
        if lower.find(&close).is_none() {
            hold_partial(&mut scan.text, &close);
        }
        Wrap::Found(scan)
    }

    /// Quotes around the whole answer; a closing quote at the end of a line ends the variant.
    fn quoted(&self, s: &str) -> Wrap {
        let Some(&(open, close)) = QUOTES.iter().find(|(o, _)| s.starts_with(*o)) else {
            return Wrap::None;
        };
        if self.source.starts_with(|c: char| QUOTES.iter().any(|(o, _)| *o == c) || c == close) {
            return Wrap::None;
        }
        let body = &s[open.len_utf8()..];
        for (i, _) in body.match_indices(close) {
            let after = &body[i + close.len_utf8()..];
            let line_rest = after.trim_start_matches([' ', '\t']);
            if line_rest.is_empty() {
                // the closing quote is the last character: left out (held until the next piece, if any, decides)
                return Wrap::Found(Scan { text: body[..i].to_string(), complete: false });
            }
            if line_rest.starts_with(['\n', '\r']) {
                return Wrap::Found(Scan { text: body[..i].to_string(), complete: !line_rest.trim().is_empty() });
            }
        }
        Wrap::Found(Scan { text: body.to_string(), complete: false })
    }

    /// Ends the variant at a line that starts a second one; holds back a last line that may still become one.
    fn cut_second(&self, scan: &mut Scan, last: bool) {
        let text = &scan.text;
        let mut checked = self.checked.borrow_mut();
        let mut at = if text.starts_with(checked.as_str()) { checked.len() } else { 0 };
        if at == 0 {
            checked.clear();
        }
        while let Some(nl) = text[at..].find('\n') {
            let line_start = at + nl + 1;
            let line = &text[line_start..];
            let line = &line[..line.find('\n').unwrap_or(line.len())];
            let complete_line = line_start + line.len() < text.len();
            #[cfg(test)]
            self.lines_checked.set(self.lines_checked.get() + 1);
            match self.second_start(line, complete_line || last) {
                Second::Yes if !text[..line_start].trim().is_empty() => {
                    scan.complete = true;
                    scan.text.truncate(line_start);
                    return;
                }
                Second::Maybe if !last && !complete_line && line.chars().count() < HOLD_LINE_CHARS => {
                    scan.text.truncate(line_start);
                    return;
                }
                _ => {}
            }
            if complete_line {
                // this line is followed by more text: what it is no longer changes
                let from = checked.len();
                checked.push_str(&text[from..line_start]);
            }
            at = line_start;
        }
    }

    /// Whether `line` starts a second variant; `complete` says nothing more comes on it.
    fn second_start(&self, line: &str, complete: bool) -> Second {
        // a long line is judged by its start, as the stream gave it when the line reached that length
        if let Some((cut, _)) = line.char_indices().nth(HOLD_LINE_CHARS - 1) {
            return match self.second_start(&line[..cut], false) {
                Second::Yes => Second::Yes,
                _ => Second::No,
            };
        }
        let norm = line.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '*' | '#' | '-' | '>' | '_')).to_lowercase();
        if norm.starts_with("{\"") || norm.starts_with("\"source_text\"") || (norm.starts_with('<') && starts_with_label(&norm[1..])) {
            return if self.source_lower.contains(&norm[..2]) { Second::No } else { Second::Yes };
        }
        // a line that may still become `{"`, `"source_text"` or one of our labels
        let mut maybe = !complete
            && ("{\"".starts_with(norm.as_str())
                || "\"source_text\"".starts_with(norm.as_str())
                || norm.strip_prefix('<').is_some_and(|n| super::LABELS.iter().any(|l| l.starts_with(n))));
        if self.translation {
            return if maybe { Second::Maybe } else { Second::No };
        }
        for h in &self.seconds {
            match marked(&norm, h, complete) {
                Second::Yes => return Second::Yes,
                Second::Maybe => maybe = true,
                Second::No => {}
            }
        }
        // the introduction again: «Here is another version:»
        if let Some(colon) = norm.find(':') {
            if norm[colon + 1..].trim_matches(['*', ' ']).is_empty() && formula(&norm[..colon], false) == Some(true) {
                return if complete { Second::Yes } else { Second::Maybe };
            }
        } else if !complete && formula(&norm, true).is_some() {
            maybe = true;
        }
        if maybe { Second::Maybe } else { Second::No }
    }

    /// Puts `<` back in label names the request neutralized ([`super::neutralize_labels`]), unless the source has
    /// the guard character itself.
    fn restore_labels(&self, text: &str) -> String {
        if self.source.contains(LABEL_GUARD) || !text.contains(LABEL_GUARD) {
            return text.to_string();
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(i) = rest.find(LABEL_GUARD) {
            out.push_str(&rest[..i]);
            let after = &rest[i + LABEL_GUARD.len_utf8()..];
            let name = after.strip_prefix('/').unwrap_or(after);
            out.push(if starts_with_label(name) { '<' } else { LABEL_GUARD });
            rest = after;
        }
        out.push_str(rest);
        out
    }
}

/// The clean variant of a whole reply (for a reply that is not streamed).
pub fn clean(source: &str, raw: &str) -> String {
    let mut r = Reply::new(source);
    r.finish(Some(raw));
    r.text().to_string()
}

#[derive(Debug, Default)]
struct Scan {
    text: String,
    complete: bool,
}

impl Scan {
    fn pending() -> Scan {
        Scan::default()
    }
}

enum Intro {
    None,
    Pending,
    Skip(usize),
}

enum Wrap {
    None,
    Pending,
    Found(Scan),
}

enum Second {
    No,
    Maybe,
    Yes,
}

struct Cursor<'a> {
    s: &'a str,
    i: usize,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<char> {
        self.s[self.i..].chars().next()
    }
    fn end(&self) -> bool {
        self.i >= self.s.len()
    }
    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.i += c.len_utf8();
            true
        } else {
            false
        }
    }
    fn space(&mut self) {
        while let Some(c) = self.peek().filter(|c| c.is_whitespace()) {
            self.i += c.len_utf8();
        }
    }
}

/// Whether `head` (lower case) is an introduction formula: whole words of [`INTRO_VOCAB`] only, one of them of
/// [`ANSWER_NOUNS`]. `Some(true)` when it starts with a word of [`POINTERS`] or is «option 1»-like (a noun with
/// a number). With `open` the last word may be unfinished and the noun may still come.
fn formula(head: &str, open: bool) -> Option<bool> {
    let head = head.trim_matches(|c: char| c.is_whitespace() || matches!(c, '*' | '#' | '_'));
    let words: Vec<&str> = head.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let Some((&first, _)) = words.split_first() else {
        // nothing but marks yet: the words may still come
        return if open { Some(false) } else { None };
    };
    let unfinished = open && head.ends_with(|c: char| c.is_alphanumeric());
    for (i, w) in words.iter().enumerate() {
        let known = INTRO_VOCAB.contains(w);
        if !known && !(unfinished && i + 1 == words.len() && INTRO_VOCAB.iter().any(|v| v.starts_with(w))) {
            return None;
        }
    }
    if !open && !words.iter().any(|w| ANSWER_NOUNS.contains(w)) {
        return None;
    }
    let numbered = words.len() == 2 && ANSWER_NOUNS.contains(&first) && words[1].chars().all(|c| c.is_ascii_digit());
    Some(POINTERS.contains(&first) || numbered)
}

/// Whether `norm` (lower case) starts with the marker `h` as a whole word followed by a number or a colon, possibly
/// after a word of [`ANSWER_NOUNS`]: «option 2», «alternatively:», «another version:». `complete` says nothing more
/// comes on the line; `Maybe` when the line may still become one.
fn marked(norm: &str, h: &str, complete: bool) -> Second {
    let Some(rest) = norm.strip_prefix(h) else {
        return if !complete && h.starts_with(norm) { Second::Maybe } else { Second::No };
    };
    let open = |r: &str| if complete || !r.is_empty() { Second::No } else { Second::Maybe };
    if rest.starts_with(|c: char| c.is_alphanumeric()) {
        return Second::No;
    }
    let mut r = rest.trim_start();
    // one word naming the answer may come between: «another version:»
    let word_len = r.find(|c: char| !c.is_alphanumeric()).unwrap_or(r.len());
    if word_len > 0 && !r.starts_with(|c: char| c.is_ascii_digit()) {
        let w = &r[..word_len];
        if word_len == r.len() && !complete {
            return if ANSWER_NOUNS.iter().any(|n| n.starts_with(w)) { Second::Maybe } else { Second::No };
        }
        if !ANSWER_NOUNS.contains(&w) {
            return Second::No;
        }
        r = r[word_len..].trim_start();
    }
    let r = r.trim_start_matches(['*', '_']);
    if r.starts_with(':') {
        return Second::Yes;
    }
    let digits = r.strip_prefix('#').unwrap_or(r);
    let n = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
    if n == 0 {
        return open(r);
    }
    let after = digits[n..].trim_start_matches(['*', '_']);
    match after.chars().next() {
        None => if complete { Second::Yes } else { Second::Maybe },
        Some(':' | '.' | ')') => Second::Yes,
        Some(_) => Second::No,
    }
}

/// The content of a JSON string that starts at `s` (after its opening quote): the decoded text so far and the byte
/// index after the closing quote when it came. An escape cut off at the end is left out until it is complete.
fn json_string(s: &str) -> (String, Option<usize>) {
    let mut out = String::new();
    let mut chars = s.char_indices().peekable();
    let mut pending_high: Option<u32> = None;
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return (out, Some(i + 1)),
            '\\' => {
                let Some((_, e)) = chars.next() else {
                    return (out, None);
                };
                match e {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'b' | 'f' => {}
                    'u' => {
                        let hex: String = (0..4).filter_map(|_| chars.next().map(|(_, h)| h)).collect();
                        if hex.len() < 4 {
                            return (out, None);
                        }
                        let Ok(code) = u32::from_str_radix(&hex, 16) else {
                            continue;
                        };
                        if (0xD800..0xDC00).contains(&code) {
                            pending_high = Some(code);
                            continue;
                        }
                        let code = match pending_high.take() {
                            Some(high) if (0xDC00..0xE000).contains(&code) => 0x10000 + ((high - 0xD800) << 10) + (code - 0xDC00),
                            _ => code,
                        };
                        out.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                    }
                    other => out.push(other),
                }
            }
            _ => out.push(c),
        }
    }
    (out, None)
}

/// `text` without spaces and tabs at the ends of its lines: Qwen3 8B ends a line with two spaces (a
/// markdown line break) that the source does not have, and they went into the user's field (154 characters selected,
/// 156 given back). The end of the whole text is trimmed already, so a line end is cut once its line break comes and
/// what was given stays the start of the variant.
fn without_line_end_spaces(text: &str) -> String {
    if !text.contains([' ', '\t']) || !text.contains('\n') {
        return text.to_string();
    }
    text.split('\n')
        .map(|line| match line.strip_suffix('\r') {
            Some(l) => format!("{}\r", l.trim_end_matches([' ', '\t'])),
            None => line.trim_end_matches([' ', '\t']).to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Removes from the end of `text` a part that may be the start of `marker`.
fn hold_partial(text: &mut String, marker: &str) {
    let lower = text.to_ascii_lowercase();
    for n in (1..marker.len()).rev() {
        if lower.ends_with(&marker[..n]) && text.is_char_boundary(text.len() - n) {
            text.truncate(text.len() - n);
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds `raw` to a reply in pieces of `step` characters; checks that the pieces add up to the variant and returns
    /// the variant, whether it completed before the end, and how many characters were fed.
    fn stream(source: &str, raw: &str, step: usize) -> (String, bool, usize) {
        let mut r = Reply::new(source);
        let mut shown = String::new();
        let chars: Vec<char> = raw.chars().collect();
        let mut fed = 0;
        let mut early = false;
        for chunk in chars.chunks(step) {
            let piece: String = chunk.iter().collect();
            fed += chunk.len();
            let p = r.push(&piece);
            shown.push_str(&p.text);
            if p.complete {
                early = true;
                break;
            }
        }
        shown.push_str(&r.finish(Some(raw)).text);
        assert_eq!(shown, r.text(), "the pieces add up to the variant ({source:?}, step {step})");
        (shown, early, fed)
    }

    /// The variant of `raw` streamed character by character and in larger pieces, equal to the one-shot cleaning.
    fn variant(source: &str, raw: &str) -> String {
        let whole = clean(source, raw);
        for step in [1, 2, 3, 5, 8, 1000] {
            assert_eq!(stream(source, raw, step).0, whole, "streamed in pieces of {step}: {raw:?}");
        }
        whole
    }

    #[test]
    fn spaces_the_model_puts_at_line_ends_do_not_reach_the_field() {
        // Qwen3 8B on a real paragraph: two spaces before the line break, 154 → 156 characters.
        let source = "Мне кажется, когда слово написано неправильно, подсказка должна отвечать только за него.\nОтдельно от этого: функция «Impove» по-прежнему ничего не меняет.";
        let raw = "Мне кажется, что при неправильном написании слова подсказка должна отвечать только за это слово.  \nОтдельно от этого: функция «Impove» по-прежнему не изменяет текст.\n";
        assert_eq!(variant(source, raw), "Мне кажется, что при неправильном написании слова подсказка должна отвечать только за это слово.\nОтдельно от этого: функция «Impove» по-прежнему не изменяет текст.");
        assert_eq!(variant("a\r\nb", "one \t\r\ntwo  \n\nthree"), "one\r\ntwo\n\nthree");
        // spaces inside a line stay; a source that has line-end spaces keeps the model's
        assert_eq!(variant("a b", "one  two\nthree"), "one  two\nthree");
        assert_eq!(variant("first  \nsecond", "first line  \nsecond line"), "first line  \nsecond line");
        assert_eq!(variant("first  \n", "first line  \nsecond line"), "first line  \nsecond line", "a line break after the spaces");
        // a selection that ends with a space (the end of the last line) still drops the model's line-end spaces
        assert_eq!(variant("first\nsecond ", "first line  \nsecond line"), "first line\nsecond line");
        assert_eq!(variant("one sentence ", "one  \ntwo"), "one\ntwo");
    }

    #[test]
    fn translation_stream_preserves_headings_in_both_languages_without_early_completion() {
        use crate::rewrite::{Action, TranslationLanguage};
        let ru = "План:\nВариант 1:\nПервый пункт.\nВариант 2:\nВторой пункт.";
        let en = "Plan:\nOption 1:\nFirst item.\nOption 2:\nSecond item.";
        let ru_intro = "Вот новый текст:\nПервая строка.";
        let en_intro = "Here is the new text:\nFirst line.";
        for (source, result, target) in [
            (ru, en, TranslationLanguage::English), (en, ru, TranslationLanguage::Russian),
            (ru_intro, en_intro, TranslationLanguage::English), (en_intro, ru_intro, TranslationLanguage::Russian),
        ] {
            for raw in [result.to_string(), format!("```text\n{result}\n```"), format!("<text>{result}</text>"), serde_json::to_string(&serde_json::json!({"text": result})).unwrap()] {
                for step in [1, 3, 8, 1000] {
                    let mut reply = Reply::for_action(source, &Action::Translate(target));
                    let mut shown = String::new();
                    let chars: Vec<_> = raw.chars().collect();
                    for chunk in chars.chunks(step) {
                        let piece = reply.push(&chunk.iter().collect::<String>());
                        assert!(!piece.complete, "translation must not cancel the engine at a heading: {raw:?}");
                        shown.push_str(&piece.text);
                    }
                    shown.push_str(&reply.finish(Some(&raw)).text);
                    assert_eq!(shown, result, "source {source:?}, raw {raw:?}, step {step}");
                }
            }
        }
        // The same guard applies to an option heading on the first line, not just inside a document.
        let mut reply = Reply::for_action("Вариант 1:\nПервый пункт.", &Action::Translate(TranslationLanguage::English));
        reply.push("Option 1:\nFirst item.");
        reply.finish(None);
        assert_eq!(reply.text(), "Option 1:\nFirst item.");
    }

    #[test]
    fn a_recorded_stream_of_gemma_3_gives_its_first_variant_and_stops() {
        // RewriteToken events of a recorded run, as the engine streamed them
        let tokens: Vec<String> = serde_json::from_str(include_str!("gemma3-json-loop.json")).unwrap();
        assert_eq!(tokens.len(), 2472);
        let source = "Dear team, I wanted to let you know that the deadline for the Peterson reports";
        let mut r = Reply::new(source);
        let mut shown = String::new();
        let mut used = 0;
        for t in &tokens {
            used += 1;
            let p = r.push(t);
            shown.push_str(&p.text);
            assert!(!shown.contains(['{', '"']) && !shown.contains("source_text"), "{shown:?}");
            if p.complete {
                break;
            }
        }
        assert_eq!(shown, "The deadline for the Peterson reports has been communicated to the team.");
        assert_eq!(r.text(), shown);
        assert!(r.is_complete());
        assert_eq!(used, 19, "complete at the second field, not after 2472 tokens");
        assert_eq!(r.finish(None).text, "", "nothing more after the end");
        assert_eq!(r.push("more").text, "");
        let whole: String = tokens.concat();
        assert_eq!(clean(source, &whole), shown);
    }

    #[test]
    fn wrappers_are_removed() {
        let src = "this sentence need fixing";
        assert_eq!(variant(src, r#"{"source_text":"This sentence needs fixing."}"#), "This sentence needs fixing.");
        assert_eq!(variant(src, "{ \"rewritten_text\" : \"Line one.\\nLine \\\"two\\\" \\u00e9\\ud83d\\ude00\" }"), "Line one.\nLine \"two\" é😀");
        assert_eq!(variant(src, r#""text": "This sentence needs fixing.""#), "This sentence needs fixing.");
        assert_eq!(variant(src, "<text>\nThis sentence needs fixing.\n</text>"), "This sentence needs fixing.");
        assert_eq!(variant(src, "<TEXT>This sentence needs fixing.</TEXT>"), "This sentence needs fixing.");
        assert_eq!(variant(src, "\"This sentence needs fixing.\""), "This sentence needs fixing.");
        assert_eq!(variant(src, "«Это предложение исправлено.»"), "Это предложение исправлено.");
        assert_eq!(variant(src, "“She said \"hi\" twice.”"), "She said \"hi\" twice.");
        assert_eq!(variant(src, "```\nThis sentence needs fixing.\n```"), "This sentence needs fixing.");
        assert_eq!(variant(src, "```text\nThis sentence needs fixing.\n```\n\nI fixed the verb."), "This sentence needs fixing.");
        assert_eq!(variant(src, "  This sentence needs fixing.  \n"), "This sentence needs fixing.");
    }

    #[test]
    fn introductions_are_removed() {
        let src = "this sentence need fixing";
        for raw in [
            "Here is the rewritten text:\nThis sentence needs fixing.",
            "Here's the rewritten text: This sentence needs fixing.",
            "Sure! Here is a revised version:\n\nThis sentence needs fixing.",
            "**Rewritten text:**\nThis sentence needs fixing.",
            "Option 1:\nThis sentence needs fixing.",
            "Here is the rewritten text:\n\"This sentence needs fixing.\"",
            "Here is the rewritten text:\n<text>This sentence needs fixing.</text>",
            "Here is the rewritten text:\n```\nThis sentence needs fixing.\n```",
        ] {
            assert_eq!(variant(src, raw), "This sentence needs fixing.", "{raw:?}");
        }
        let ru = "это предложение надо исправить";
        assert_eq!(variant(ru, "Вот переписанный текст:\nЭто предложение нужно исправить."), "Это предложение нужно исправить.");
        assert_eq!(variant(ru, "Конечно! Вот исправленный текст: Это предложение нужно исправить."), "Это предложение нужно исправить.");
        assert_eq!(variant(ru, "Исправленный текст:\n\nЭто предложение нужно исправить."), "Это предложение нужно исправить.");
    }

    #[test]
    fn a_second_variant_ends_the_first() {
        let src = "this sentence need fixing";
        for raw in [
            "This sentence needs fixing.\n\nOption 2:\nThis sentence must be fixed.",
            "Option 1: This sentence needs fixing.\n\nOption 2: This sentence must be fixed.",
            "This sentence needs fixing.\n\n**Alternatively:** This sentence must be fixed.",
            "This sentence needs fixing.\nOr: This sentence must be fixed.",
            "\"This sentence needs fixing.\"\n\"This sentence must be fixed.\"",
            "<text>This sentence needs fixing.</text>\n<text>This sentence must be fixed.</text>",
            "This sentence needs fixing.\n{\"source_text\":\"This sentence must be fixed.\"}",
            "{\"text\":\"This sentence needs fixing.\"}\n{\"text\":\"This sentence must be fixed.\"}",
            "This sentence needs fixing.\n<text>This sentence must be fixed.",
        ] {
            assert_eq!(variant(src, raw), "This sentence needs fixing.", "{raw:?}");
            let (_, early, fed) = stream(src, raw, 1);
            assert!(early && fed < raw.chars().count(), "complete before the end: {raw:?}");
        }
        let ru = "это предложение надо исправить";
        assert_eq!(variant(ru, "Это предложение нужно исправить.\n\nВариант 2: Это предложение следует исправить."), "Это предложение нужно исправить.");
        assert_eq!(variant(ru, "Это предложение нужно исправить.\nДругой вариант: Это предложение следует исправить."), "Это предложение нужно исправить.");
    }

    #[test]
    fn the_source_keeps_its_own_quotes_labels_introductions_and_lines() {
        assert_eq!(variant("\"hi\" she said", "\"Hi,\" she said."), "\"Hi,\" she said.");
        assert_eq!(variant("Here is the plan: we ship friday", "Here is the plan: we ship on Friday."), "Here is the plan: we ship on Friday.");
        assert_eq!(variant("<b>bold</b> text", "<b>Bold</b> text."), "<b>Bold</b> text.");
        assert_eq!(variant("{\"a\":1} is json", "{\"a\": 1} is JSON."), "{\"a\": 1} is JSON.");
        let list = "Pros:\nfast\nOption A is cheaper\nOr: wait a week";
        assert_eq!(variant(list, "Pros:\nFast.\nOption A is cheaper.\nOr: wait a week."), "Pros:\nFast.\nOption A is cheaper.\nOr: wait a week.");
        // paragraphs and lists of the variant stay
        assert_eq!(variant("one. two", "First paragraph.\n\nSecond paragraph.\n- item\n- item"), "First paragraph.\n\nSecond paragraph.\n- item\n- item");
        // a quote in the middle is text
        assert_eq!(variant("he said hi", "He said \"hi\" and left."), "He said \"hi\" and left.");
        assert_eq!(variant("ok", "Sure, I can help with that."), "Sure, I can help with that.", "chatter without an introduction word stays");
    }

    #[test]
    fn content_that_looks_like_an_introduction_stays() {
        // the start of the variant was taken for an introduction
        for (src, raw) in [
            ("fixed the bug: removed the old cache", "Corrected the bug: removed the old cache."),
            ("onboarding faster: two steps less", "Improved onboarding speed: removed two steps."),
            ("we revised doc: added 3 sections", "Revised the document: added three new sections."),
            ("итог: все работает", "Результат: всё работает."),
            ("we changed pricing\nnew plans", "Revised pricing\nNew plans are cheaper."),
            ("plan: ship friday", "Here is the plan: we ship on Friday."),
            ("ok", "Sure, I can help with that."),
        ] {
            assert_eq!(variant(src, raw), raw, "{raw:?}");
        }
        // a formula alone on the first line is still an introduction, and after a pointer the variant may follow it
        assert_eq!(variant("итог: все работает", "Результат:\nВсё работает."), "Всё работает.");
        assert_eq!(variant("x", "Here's the rewritten text: Result: all works."), "Result: all works.");
        assert_eq!(variant("x", "Option 1: Revised pricing."), "Revised pricing.");
        // only the first line: a formula on a later line is text (or a second variant), never an introduction
        assert_eq!(variant("a. b", "First line.\nRewritten text: second line."), "First line.\nRewritten text: second line.");
    }

    #[test]
    fn ordinary_lines_do_not_end_the_variant() {
        // plain prefixes of «option», «another», «version» cut the variant
        for (src, raw) in [
            ("things to bring:\n- snacks (if you want)", "Things to bring:\n- Optional: snacks"),
            ("first do x. then y", "First, do X.\nAnother step: do Y."),
            ("ship now or wait", "We could ship now.\nAlternatively, we could wait."),
            ("release notes", "Release notes.\nVersioning follows semver.\nOptions are listed below."),
            ("plan", "Plan.\nOr maybe later.\nOption 2 is cheaper than the first."),
            ("x", "Text.\nVariants differ in size."),
        ] {
            assert_eq!(variant(src, raw), raw, "{raw:?}");
        }
        // with a number, a colon or the introduction again a second variant still ends the first
        let src = "this sentence need fixing";
        for raw in [
            "This sentence needs fixing.\nOption 2\nThis sentence must be fixed.",
            "This sentence needs fixing.\nVersion #2. This sentence must be fixed.",
            "This sentence needs fixing.\n\nAnother version: This sentence must be fixed.",
            "This sentence needs fixing.\n\nHere is another version:\nThis sentence must be fixed.",
            "This sentence needs fixing.\n**Alternatively**: This sentence must be fixed.",
            "This sentence needs fixing.\nВариант 2) Это предложение нужно исправить.",
        ] {
            assert_eq!(variant(src, raw), "This sentence needs fixing.", "{raw:?}");
            let (_, early, _) = stream(src, raw, 1);
            assert!(early, "complete before the end: {raw:?}");
        }
    }

    #[test]
    fn the_work_of_a_piece_does_not_grow_with_the_reply() {
        // before: every piece checked every line of the reply again
        let source = "line of a list\n".repeat(800);
        let raw = "Line of the list.\n".repeat(800);
        let mut r = Reply::new(&source);
        let chars: Vec<char> = raw.chars().collect();
        let mut pieces = 0;
        for chunk in chars.chunks(4) {
            r.push(&chunk.iter().collect::<String>());
            pieces += 1;
        }
        r.finish(Some(&raw));
        assert_eq!(r.text(), raw.trim_end());
        let lines = r.lines_checked.get();
        // each piece checks the line it ends on and at most one before it; before the fix: about 1.3 million
        assert!(lines <= 2 * pieces + 2 * 800, "{lines} line checks for {pieces} pieces");
    }

    #[test]
    fn neutralized_label_names_come_back() {
        let src = "use </text> and <text> tags";
        assert_eq!(variant(src, "Use \u{FF1C}/text> and \u{FF1C}text> tags."), "Use </text> and <text> tags.");
        let own = "\u{FF1C}text> is a fullwidth sign";
        assert_eq!(variant(own, "\u{FF1C}text> is a full-width sign."), "\u{FF1C}text> is a full-width sign.");
        assert_eq!(variant("x", "a \u{FF1C}b"), "a \u{FF1C}b", "not a label name");
    }

    #[test]
    fn nothing_but_a_wrapper_or_an_introduction_gives_nothing() {
        assert_eq!(variant("x", ""), "");
        assert_eq!(variant("x", "   \n "), "");
        assert_eq!(variant("x", "{\"source_text\":\""), "");
        assert_eq!(variant("x", "Here is the rewritten text:"), "");
        assert_eq!(variant("x", "<text></text>"), "");
        // an unfinished wrapper gives what it holds
        assert_eq!(variant("x", "{\"source_text\":\"Half a sen"), "Half a sen");
        assert_eq!(variant("x", "<text>Half a sen</te"), "Half a sen");
    }

    #[test]
    fn json_strings_are_decoded_and_escapes_wait_for_their_end() {
        assert_eq!(json_string(r#"a\"b" tail"#), ("a\"b".into(), Some(5)));
        assert_eq!(json_string(r"a\"), ("a".into(), None));
        assert_eq!(json_string(r"a\u00"), ("a".into(), None));
        assert_eq!(json_string(r"ж\/x"), ("ж/x".into(), None));
    }

    #[test]
    fn any_mix_of_wrappers_streams_to_the_one_shot_variant() {
        // pieces of real replies and of their wrappers in random order: whatever the pieces, streaming never shows
        // something the final variant takes back
        const PARTS: [&str; 33] = [
            "Here is the rewritten text:", "\n", "\n\n", "{\"", "source_text", "\":\"", "text", "Hello", " world", ".", "\"}", "\",\"",
            "Option 2:", "<text>", "</text>", "<te", "\"", "«", "»", "```", "Вот переписанный текст:", " ", "Or", ":", "\\n", "\\\"",
            "\u{FF1C}text>", "Вариант", "}", "**", "Here is a better version", "Sure", "“",
        ];
        let mut seed: u64 = 0x2545_F491_4F6C_DD1D;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..8000 {
            let n = 1 + (next() % 12) as usize;
            let raw: String = (0..n).map(|_| PARTS[(next() % PARTS.len() as u64) as usize]).collect();
            let source = if next() % 4 == 0 { "\"quoted\" source with Option and <text>" } else { "plain source" };
            let whole = clean(source, &raw);
            for step in [1, 3] {
                assert_eq!(stream(source, &raw, step).0, whole, "pieces of {step}: {raw:?} for {source:?}");
            }
        }
    }
}
