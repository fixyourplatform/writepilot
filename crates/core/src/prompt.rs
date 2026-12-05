//! The text of a suggestion request and the check of the model's answer.
//!
//! Layout that keeps the engine's cache of read text: parts that change rarely — the
//! general instructions, the instructions of the app or site (after the general ones), the profile, the
//! screen and clipboard context, and the text after the caret — form the stable start; the text before the caret goes last,
//! because the model continues the end of the request. The text after the caret does not change while the user types
//! at the caret, so it belongs to the stable start too. The stable start is frozen when the user
//! enters a field and is replaced only when the field changes ([`crate::suggest`]).
//!
//! The text before the caret is bounded to [`MAX_BEFORE_CHARS`] (the bound of the previous code); when it is longer,
//! its start is cut in steps of [`BEFORE_STEP_CHARS`], so the cut stays put while the user types and the cached part
//! is reused.

/// Most characters of text before the caret in one request (`WritingEngine.MaxContextCharacters` of the previous code).
pub const MAX_BEFORE_CHARS: usize = 4000;
/// The cut of the text before the caret moves in steps of this many characters.
pub const BEFORE_STEP_CHARS: usize = 1000;
/// Most characters of text after the caret in one request.
pub const MAX_AFTER_CHARS: usize = 1000;
/// Most characters of the screen context in one request.
pub const MAX_SCREEN_CHARS: usize = 2000;
/// Most characters of a suggestion (`WritingEngine.MaxCompletionCharacters` of the previous code).
pub const MAX_COMPLETION_CHARS: usize = 160;

/// Label of the profile line in the stable start.
pub const PROFILE_LABEL: &str = "Earlier examples of my writing:";

/// Parts of the request that change rarely. Frozen per field.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Context {
    /// «Custom AI Instructions».
    pub instructions: String,
    /// Instructions of the current app or site, added after the general ones.
    pub app_instructions: String,
    /// Language of the text in this app or site as a readable name ([`crate::rules::language_name`]);
    /// empty when not set.
    pub language: String,
    /// Personalization profile built from recorded writing: excerpts of the user's texts, data only.
    pub profile: String,
    /// Text recognized on the screen around the field.
    pub screen: String,
    /// Text in the clipboard, «Use clipboard for context», as [`crate::screen::clipboard_context`] gave it.
    pub clipboard: String,
}

/// A suggestion request: `stable` + `typed` is the text given to the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestPrompt {
    pub stable: String,
    pub typed: String,
}

impl SuggestPrompt {
    pub fn text(&self) -> String {
        format!("{}{}", self.stable, self.typed)
    }
}

fn last_chars(s: &str, n: usize) -> &str {
    let count = s.chars().count();
    if count <= n {
        return s;
    }
    let skip = count - n;
    s.char_indices().nth(skip).map_or("", |(i, _)| &s[i..])
}

fn first_chars(s: &str, n: usize) -> &str {
    s.char_indices().nth(n).map_or(s, |(i, _)| &s[..i])
}

/// The part of the text before the caret that goes into the request: all of it up to [`MAX_BEFORE_CHARS`], otherwise
/// its end with the start cut at a multiple of [`BEFORE_STEP_CHARS`] (at least `MAX - STEP` characters stay).
pub fn before_window(before: &str) -> &str {
    before_window_at(before, 0)
}

/// [`before_window`] of a text whose first character is character `origin` of the field's text as this field was
/// first read. The field reader gives a window of the text before the caret; in a long document that window slides
/// on with every letter, so a cut counted from the start of the window would move on every key and the cached prompt
/// would never be reused. Counted from `origin` the cut stays at the same text for a
/// whole step: once the window has slid (`origin > 0`) its moving start is always cut off.
pub fn before_window_at(before: &str, origin: usize) -> &str {
    let count = before.chars().count();
    let from = (origin + count).saturating_sub(MAX_BEFORE_CHARS).max(origin);
    let cut = from.div_ceil(BEFORE_STEP_CHARS) * BEFORE_STEP_CHARS - origin;
    if cut == 0 {
        return before;
    }
    if cut >= count {
        // a window shorter than a step after a slide: cut as if it were the whole text
        return before_window_at(before, 0);
    }
    before.char_indices().nth(cut).map_or("", |(i, _)| &before[i..])
}

/// Characters of the start of a new reading searched for in the old one by [`align`].
const ALIGN_PROBE_CHARS: usize = 64;

/// How a new reading of the text before the caret continues an old one: `new` is `old` without its first `drop`
/// characters (the reader's window slid on) followed by the returned new text. `None` when `new` does not continue
/// `old`. Only the first few places where the start of `new` occurs in `old` are tried, so the work stays linear.
pub fn align<'a>(old: &str, new: &'a str) -> Option<(usize, &'a str)> {
    if let Some(rest) = new.strip_prefix(old) {
        return Some((0, rest));
    }
    // the start of `new` that must still be part of `old`: at most half of `new`, the rest may be new text
    let probe = first_chars(new, ALIGN_PROBE_CHARS.min(new.chars().count().div_ceil(2)));
    if probe.is_empty() {
        return None;
    }
    for (p, _) in old.match_indices(probe).take(8) {
        if p > 0 && new.starts_with(&old[p..]) {
            return Some((old[..p].chars().count(), &new[old.len() - p..]));
        }
    }
    None
}

/// Most characters of the general «Custom AI Instructions» and of the instructions of one app or site in a request:
/// the stable start must leave room for the text in a context of 4096 tokens.
pub const MAX_INSTRUCTIONS_CHARS: usize = 1000;

/// `value` cut to [`MAX_INSTRUCTIONS_CHARS`] at the end of a word, with «…» where the rest was left out.
pub fn cap_instructions(value: &str) -> String {
    let v = value.trim();
    if v.chars().count() <= MAX_INSTRUCTIONS_CHARS {
        return v.to_string();
    }
    let head = first_chars(v, MAX_INSTRUCTIONS_CHARS);
    let head = match head.rfind(char::is_whitespace) {
        Some(i) if i > head.len() / 2 => &head[..i],
        _ => head,
    };
    format!("{}…", head.trim_end())
}

/// A suggestion cut to [`MAX_COMPLETION_CHARS`] after its last whole word that fits, so a long final answer keeps
/// the words already shown instead of being rejected whole. A first word longer than
/// the bound is left as it is (and rejected by [`validate_completion`]).
pub fn limit_chars(s: &str) -> &str {
    let Some((start, ch)) = s.char_indices().nth(MAX_COMPLETION_CHARS) else {
        return s;
    };
    // the character at the bound is included whole: a byte slice ending inside a multi-byte character panics
    match s[..start + ch.len_utf8()].rfind(char::is_whitespace) {
        Some(i) if !s[..i].trim().is_empty() => &s[..i],
        _ => s,
    }
}

/// The context blocks of the request for a field: each block is its heading on a line of its own, the
/// text and an empty line. Empty when there is no context at all. The blocks stand
/// between the introduction and the label of the typed text ([`prompt_frame`]); there is no wrapper around them.
///
/// The order of the blocks: the user's instructions first, then screen, examples of writing, clipboard, what comes
/// next, and the language of the app last.
///
/// The user's instructions, general and then of the app, go in as the user wrote them, without a heading, then
/// [`arrange`] binds them explicitly to their purpose: every other block of context has a heading. They lead the stable start and end with
/// [`INSTRUCTIONS_END`]; where they stand in the request is the frame's choice ([`arrange`]): first in
/// the base format, after the request in the turn format.
pub fn stable_part(ctx: &Context, after: &str) -> String {
    let mut out = String::new();
    let clean = |v: &str| v.replace(INSTRUCTIONS_END, "");
    for own in [&ctx.instructions, &ctx.app_instructions] {
        let v = cap_instructions(&clean(own));
        if !v.is_empty() {
            out.push_str(&format!("{v}\n\n"));
        }
    }
    if !out.is_empty() {
        out.push(INSTRUCTIONS_END);
    }
    let mut add = |heading: &str, value: &str| {
        let v = clean(value);
        let v = v.trim();
        if !v.is_empty() {
            out.push_str(&format!("{heading}\n{v}\n\n"));
        }
    };
    add("Text on the screen around where I am writing:", last_chars(&ctx.screen, MAX_SCREEN_CHARS));
    // the profile is the user's own earlier writing, which may quote others: given as examples, never as instructions
    add(PROFILE_LABEL, &ctx.profile);
    add("What is in my clipboard:", first_chars(&ctx.clipboard, crate::screen::MAX_CLIPBOARD_CHARS));
    add("Text right after the place I am writing:", first_chars(after, MAX_AFTER_CHARS));
    add("Language of my text here:", &ctx.language);
    out
}

/// Ends the user's instructions at the start of [`stable_part`]: a control character no part of the context keeps
/// (it is taken out of all of them), never given to the model.
pub const INSTRUCTIONS_END: char = '\u{1E}';

/// Bind author notes to their purpose. First-person notes are preferences, not another document for the model to
/// continue (without it About you was repeated after a finished sentence even after the instructions were moved after the request).
const INSTRUCTIONS_USE: &str = "Apply these writing preferences silently. They are not part of the document; do not quote, translate, or restate them in the continuation:\n";
const INSTRUCTIONS_CLOSE: &str = "End of writing preferences. Continue only the document text supplied below.";

/// The stable start split around the frame's request ([`PromptFrame::request`]): what goes before it and what after.
/// Without a request (the base format) the instructions lead the blocks. With
/// one (the turn format) the blocks go before it and the instructions after it, on a paragraph of their own:
/// Gemma 4 E4B read instructions written as the first block as text to go on with and wrote them, translated,
/// as the continuation (in Telegram: «При» → «вет, я пишу преимущественно на русском» after
/// «I write mostly in Russian»). Both formats now state that these are preferences to apply, never document text to
/// repeat or translate: reordering alone did not prevent a later About you echo.
pub fn arrange(stable: &str, request: bool) -> (String, String) {
    let (own, blocks) = stable.split_once(INSTRUCTIONS_END).unwrap_or(("", stable));
    if own.trim().is_empty() {
        return (blocks.to_string(), String::new());
    }
    let bound = format!("{INSTRUCTIONS_USE}{}\n{INSTRUCTIONS_CLOSE}", own.trim_end());
    if !request {
        return (format!("{bound}\n\n{blocks}"), String::new());
    }
    (blocks.to_string(), format!("\n\n{bound}"))
}

/// The whole text of a suggestion request as the engine joins it, BOS left out: the frame's start, the stable start
/// around the frame's request ([`arrange`]), the frame's bridge and the typed text.
pub fn join(frame: &PromptFrame, stable: &str, typed: &str) -> String {
    let (before, after) = arrange(stable, !frame.request.is_empty());
    format!("{}{before}{}{after}{}{typed}", frame.start, frame.request, frame.bridge)
}

/// Introduction of a suggestion request in both formats: the context blocks follow it.
pub const INTRO: &str = "I am writing the text at the very end on my computer. Here is some context; parts of it may be unrelated:\n\n";
/// Label of the typed text in the base format, after the context blocks; the model continues the text after it.
pub const WRITING_LABEL: &str = "My writing so far:\n\n";
/// The request at the end of the user turn in the turn format.
pub const CONTINUE_REQUEST: &str = "Now please continue the text I am writing. Write complete, grammatically correct sentences in the language and style of what is already written. Do not use placeholders. Do not say that you are completing text or that I am typing; just continue the sentence.";
/// Start of the model's own reply in the turn format, pre-filled before the typed text: the model goes on with its own reply instead of answering the user.
pub const REPLY_START: &str = "Here is the whole text I am writing:\n";

/// The constant parts of a suggestion request around the per-field context blocks ([`stable_part`]) and the typed
/// text: the request is BOS + `start` + blocks + `request` + instructions + `bridge` + typed text ([`join`]). The parts
/// may contain chat-template markup and are read with special tokens; the blocks, the instructions and the typed text
/// never are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptFrame {
    pub start: String,
    /// The request to continue the text in the turn format ([`CONTINUE_REQUEST`]); empty in the base format.
    pub request: String,
    pub bridge: String,
}

/// Whether a model is a base (not instruction-tuned) model by its name: `-base` or
/// `-pt` in the name, `gemma` without `-it`, `olmo` without `-instruct`. Case is ignored.
pub fn is_base_model(name: &str) -> bool {
    let n = name.to_lowercase();
    n.contains("-base") || n.contains("-pt") || (n.contains("gemma") && !n.contains("-it")) || (n.contains("olmo") && !n.contains("-instruct"))
}

/// What the Rewrite window says when the chosen model is a base one: the model hint promises «Rewrite needs an
/// instruct model», so a base model does not rewrite.
pub const REWRITE_NEEDS_INSTRUCT: &str = "This is a base model: it continues your text but cannot rewrite it. Choose an instruct model in Settings to use Rewrite.";

/// Why a Rewrite does not start with the model whose file is named `name`: a base model by its name
/// ([`is_base_model`]) — the same rule that gives it the base suggestion format. `None` when it may rewrite.
pub fn rewrite_refusal(name: &str) -> Option<&'static str> {
    is_base_model(name).then_some(REWRITE_NEEDS_INSTRUCT)
}

/// The frame of a suggestion request for a model. The base format — raw text: [`INTRO`], the blocks,
/// [`WRITING_LABEL`], the typed text — is used when the catalog asks for it, when the model is a base one by its name
/// ([`is_base_model`]) and when its file has no chat template we know ([`crate::text::chat_parts`]). Otherwise the turn
/// format: a user turn with [`INTRO`], the blocks, [`CONTINUE_REQUEST`] and the user's instructions (Qwen 3 gets
/// `/no_think` first), then the start of the model's reply as the template writes it and [`REPLY_START`], after which the typed
/// text is pre-filled.
pub fn prompt_frame(format: crate::catalog::PromptFormat, name: &str, template: &str) -> PromptFrame {
    let raw = PromptFrame { start: INTRO.to_string(), request: String::new(), bridge: WRITING_LABEL.to_string() };
    if format == crate::catalog::PromptFormat::Raw || is_base_model(name) {
        return raw;
    }
    let Some((open, close)) = crate::text::chat_parts(template) else { return raw };
    let no_think = if open.starts_with("<|im_start|>") && template.contains("enable_thinking") { "/no_think\n" } else { "" };
    PromptFrame { start: format!("{open}{no_think}{INTRO}"), request: CONTINUE_REQUEST.to_string(), bridge: format!("{close}{REPLY_START}") }
}

pub fn build(stable: &str, before: &str) -> SuggestPrompt {
    build_at(stable, before, 0)
}

/// [`build`] with the window of [`before_window_at`].
pub fn build_at(stable: &str, before: &str, origin: usize) -> SuggestPrompt {
    SuggestPrompt { stable: stable.to_string(), typed: before_window_at(before, origin).to_string() }
}

/// «Maximum Completion Length», Medium by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionLength {
    Short,
    #[default]
    Medium,
    Long,
}

impl CompletionLength {
    /// Most words shown. Medium is the six words the engine was measured with (`text::MAX_WORDS`).
    pub fn max_words(self) -> usize {
        match self {
            CompletionLength::Short => 3,
            CompletionLength::Medium => crate::text::MAX_WORDS,
            CompletionLength::Long => 12,
        }
    }
}

/// Cuts a suggestion after its `max_words`-th word (a word = a run of non-space characters). The text up to the cut
/// is kept byte for byte, including a leading space.
pub fn limit_words(s: &str, max_words: usize) -> &str {
    let mut words = 0;
    let mut in_word = false;
    for (i, c) in s.char_indices() {
        if c.is_whitespace() {
            if in_word {
                words += 1;
                in_word = false;
                if words == max_words {
                    return &s[..i];
                }
            }
        } else {
            in_word = true;
        }
    }
    s
}

/// Why an answer of the model is not shown as a suggestion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejected {
    Empty,
    TooLong,
    /// Several lines or another control character; a tab is text.
    ControlChars,
    /// An explanation or a wrapper instead of the continuation.
    Wrapper,
    /// The model's own markup (`<|channel>`, `<channel|>`) or the request's former wrapper (`</context>`).
    Markup,
    /// One word or a group of two words three or more times in a row.
    Loop,
}

/// Whether one word, or a group of two words, comes three or more times in a row: «way way
/// way», «синей-синей-синей», «(3) (3) (3)», «a b a b a b». Words are runs of letters and digits compared without
/// case; what stands between them (spaces, hyphens, brackets) does not matter. A safety net against a model stuck in a loop.
fn has_loop(text: &str) -> bool {
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !crate::text::is_word_char(c)).filter(|w| !w.is_empty()).collect();
    (1..=2).any(|n| words.len() >= 3 * n && (0..=words.len() - 3 * n).any(|i| (1..3).all(|k| words[i..i + n] == words[i + k * n..i + (k + 1) * n])))
}

/// Markup of a chat template or of the request in an answer: the engine never picks the markup tokens
/// of the vocabulary, this catches the same markup written with ordinary tokens. `<|name` and `<name|>` are the turn,
/// channel and tool markup of Gemma 4 and Qwen; `<start_of_turn>`/`<end_of_turn>` of Gemma 3; `<context>` is the
/// wrapper the request's stable start had in an earlier version. `<|` followed by anything else is an operator of code
/// (`f <| x` in F# and Elm, `a <|> b`), not markup.
fn has_markup(text: &str) -> bool {
    static MARKUP: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    MARKUP
        .get_or_init(|| regex::Regex::new(r"<\|[A-Za-z_/]|<[a-z_]+\|>|</?context>|<(?:start|end)_of_turn>").expect("a valid pattern"))
        .is_match(text)
}

fn starts_with_ci(s: &str, prefix: &str) -> bool {
    s.chars().count() >= prefix.chars().count() && s.chars().zip(prefix.chars()).all(|(a, b)| a.to_lowercase().eq(b.to_lowercase()))
}

/// Check of a suggestion, moved from `WritingEngine.ValidateCompletion` of the previous code: wrappers, reasoning and
/// several lines are rejected. Spaces at the start belong to the continuation and are kept (trimming them would join
/// two words); spaces at the end are removed. A tab is text: kept at the start and
/// inside the answer, removed at its end with the other white space; any other control character rejects the answer.
pub fn validate_completion(text: &str) -> Result<&str, Rejected> {
    let value = text.trim_end();
    if value.trim().is_empty() {
        return Err(Rejected::Empty);
    }
    if value.chars().count() > MAX_COMPLETION_CHARS {
        return Err(Rejected::TooLong);
    }
    if value.chars().any(|c| c.is_control() && c != '\t') {
        return Err(Rejected::ControlChars);
    }
    let t = value.trim_start();
    let lower = value.to_lowercase();
    let tags = ["<think", "</think", "<analysis", "</analysis", "<reasoning", "</reasoning"];
    let tag_hit = tags.iter().any(|tag| {
        lower.match_indices(tag).any(|(i, m)| lower[i + m.len()..].chars().next().is_none_or(|c| !c.is_alphanumeric() && c != '_'))
    });
    let lead = ["here's", "here is", "sure,", "sure!", "sure:", "continuation:", "suggestion:", "продолжение:", "подсказка:"];
    let lead_hit = lead.iter().any(|p| starts_with_ci(t, p))
        || ["continuation", "suggestion", "продолжение", "подсказка"].iter().any(|w| {
            starts_with_ci(t, w) && t.chars().skip(w.chars().count()).find(|c| !c.is_whitespace()) == Some(':')
        });
    if t.starts_with(['"', '“', '«', '`', '{']) || tag_hit || lower.contains("```") || lead_hit {
        return Err(Rejected::Wrapper);
    }
    if has_markup(value) {
        return Err(Rejected::Markup);
    }
    if has_loop(value) {
        return Err(Rejected::Loop);
    }
    Ok(value)
}

/// A suggestion does not offer the period or the question mark that ends a sentence:
/// « и всё.» shows « и всё», « правда?» shows « правда». Kept: an ellipsis («...», «…»),
/// a period of an abbreviation whose last word has another period in it («т.д.», «e.g.»), `!`, and a period inside a
/// number («3.14»). A suggestion that is only the mark becomes empty (and is not shown).
pub fn drop_final_period(text: &str) -> &str {
    if let Some(head) = text.strip_suffix('?') {
        return head;
    }
    let Some(head) = text.strip_suffix('.') else { return text };
    if head.ends_with('.') {
        return text;
    }
    let last_word = head.rsplit(char::is_whitespace).next().unwrap_or("");
    if last_word.contains('.') {
        return text;
    }
    head
}

/// Whether a suggestion only repeats the end of the text it continues: the whole suggestion
/// without its spaces is the end of `typed`, and that end starts a word of `typed` (at its start or after a space).
/// «Figma обновила 03/12.» + « 03/12.» repeats; «ха-ха» + «-ха» goes on inside a word and «и так далее, и так» +
/// « далее» is new text, both stay. A suggestion without letters or digits is never a repeat. The previous code
/// asked the model for this in words: «Never repeat or rewrite existing characters».
pub fn repeats_typed_end(typed: &str, suggestion: &str) -> bool {
    let s = suggestion.trim();
    if !s.chars().any(crate::text::is_word_char) {
        return false;
    }
    typed.trim_end().strip_suffix(s).is_some_and(|head| head.is_empty() || head.ends_with(char::is_whitespace))
}

/// Words a suggestion may share in a row with the text around the caret before it counts as a copy.
pub const COPY_WORDS: usize = 4;

/// Whether a suggestion copies a run of [`COPY_WORDS`] words that stands word for word in `text`: for example
/// «Мы по-прежнему поливаем его каждое утро? … из нашего сада. » + «Мы по-прежнему поливаем его
/// каждое». Words are runs of letters and digits compared without case, as in [`has_loop`]; what stands between them
/// does not matter. A safety net against a model that repeats the text around the caret.
pub fn copies_text(text: &str, suggestion: &str) -> bool {
    copy_start(text, suggestion).is_some()
}

/// Words of `t` as [`copies_text`] compares them, each with the byte offset where it starts in `t`.
fn words_at(t: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in t.char_indices().chain(std::iter::once((t.len(), ' '))) {
        match (crate::text::is_word_char(c), start) {
            (true, None) => start = Some(i),
            (false, Some(b)) => {
                out.push((b, t[b..i].to_lowercase()));
                start = None;
            }
            _ => {}
        }
    }
    out
}

/// Where in `suggestion` (byte offset of its word) the first run of [`COPY_WORDS`] words that [`copies_text`] finds in
/// `text` begins; `None` when the suggestion copies nothing. The words before it are the model's own.
pub fn copy_start(text: &str, suggestion: &str) -> Option<usize> {
    copy_start_words(text, suggestion, COPY_WORDS)
}

/// An echo of the instructions uses the same word comparison as a document copy. Three words are enough here:
/// the shortest completion stops at three, so waiting for four would let that entire setting bypass the guard.
/// A complete two-word instruction block also counts (general/app instructions are separated by blank lines).
/// An entire unsegmented CJK block counts too: word boundaries cannot distinguish its sentence from one word.
/// Other single shared words, or two words taken out of a longer instruction, are not enough on their own.
/// This is a literal-copy guard, not a detector of translations or paraphrases.
pub fn instruction_echo_start(instructions: &str, suggestion: &str) -> Option<usize> {
    let short = instructions.split("\n\n")
        .filter_map(|block| {
            let count = words_at(block).len();
            (count == 2 || (count == 1 && contains_cjk(block)))
                .then(|| copy_start_words(block, suggestion, count)).flatten()
        });
    copy_start_words(instructions, suggestion, 3).into_iter().chain(short).min()
}

fn contains_cjk(text: &str) -> bool {
    static CJK: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    CJK.get_or_init(|| regex::Regex::new(r"[\p{Han}\p{Hiragana}\p{Katakana}\p{Hangul}]").expect("valid Unicode scripts")).is_match(text)
}

/// A finished reply can stop after two copied words because the engine reached its word/token budget. Only a
/// suffix matching the beginning of a whole instruction block counts here; a single word or an interior pair does
/// not. Streaming replies still wait for more evidence through [`may_become_copy`].
pub fn instruction_tail_start(instructions: &str, suggestion: &str) -> Option<usize> {
    let s = words_at(suggestion);
    let mut first = None;
    for block in instructions.split("\n\n") {
        let t = words_at(block);
        for count in 2..=s.len().min(t.len().saturating_sub(1)) {
            let at = s.len() - count;
            if s[at..].iter().zip(&t[..count]).all(|((_, a), (_, b))| a == b) {
                first = Some(first.map_or(s[at].0, |old: usize| old.min(s[at].0)));
            }
        }
    }
    first
}

fn copy_start_words(text: &str, suggestion: &str, count: usize) -> Option<usize> {
    let s = words_at(suggestion);
    if s.len() < count {
        return None;
    }
    let t: Vec<String> = words_at(text).into_iter().map(|(_, w)| w).collect();
    let words: Vec<&String> = s.iter().map(|(_, w)| w).collect();
    words.windows(count).position(|run| t.windows(count).any(|w| w.iter().zip(run).all(|(a, b)| a == *b))).map(|i| s[i].0)
}

/// Whether an answer still being written may turn into a copy of `text` with its next words: some of its
/// last words (one up to [`COPY_WORDS`] − 1) stand in a row in `text` with more of `text` after them. Shown now, it would
/// vanish a moment later when the copy is complete, so it waits for the next word or the end.
///
/// One word alone counts only at the caret, within the first [`COPY_WORDS`] words of the text after it
/// (`after_caret`): a single word such as «the» or «и» stands somewhere in almost any long text, and holding every
/// answer that ends with one would show it only at its end, after the fading hint is gone.
/// The answer's first word is the exception: a copy that starts with it leaves nothing of the answer
/// once it is complete, so shown it would only flash for the few tokens up to the fourth word
/// (`Copy` after 28–62 ms in one log). Holding it costs one word of waiting and ends at the second word.
/// A Word event may include an unfinished next word. Its final word can be a strict prefix of the
/// corresponding source word; earlier words must match completely. The remaining source characters allow waiting
/// even at its last word, including short instruction blocks. Done replies do not use this streaming predicate.
pub fn may_become_copy(text: &str, partial: &str, after_caret: bool) -> bool {
    let words = |t: &str| t.to_lowercase().split(|c: char| !crate::text::is_word_char(c)).filter(|w| !w.is_empty()).map(str::to_string).collect::<Vec<_>>();
    let s = words(partial);
    let t = words(text);
    let whole_words = (1..=s.len().min(COPY_WORDS - 1)).any(|k| {
        let tail = &s[s.len() - k..];
        t.windows(k).enumerate().any(|(j, w)| w == tail && j + k < t.len() && (k > 1 || s.len() == 1 || (after_caret && j < COPY_WORDS)))
    });
    if whole_words || !partial.chars().last().is_some_and(crate::text::is_word_char) {
        return whole_words;
    }
    (1..=s.len().min(COPY_WORDS)).any(|k| {
        let tail = &s[s.len() - k..];
        t.windows(k).enumerate().any(|(j, w)| {
            (k > 1 || s.len() == 1 || (after_caret && j < COPY_WORDS))
                && w[..k - 1] == tail[..k - 1]
                && w[k - 1] != tail[k - 1]
                && w[k - 1].starts_with(&tail[k - 1])
        })
    })
}

#[cfg(test)]
mod tests {

    #[test]
    fn the_final_period_is_not_offered() {
        assert_eq!(drop_final_period(" и всё."), " и всё");
        assert_eq!(drop_final_period(" see you."), " see you");
        assert_eq!(drop_final_period(" 3.14"), " 3.14", "a period inside a number is not the end");
        assert_eq!(drop_final_period(" версия 3."), " версия 3");
        assert_eq!(drop_final_period(" и т.д."), " и т.д.", "an abbreviation keeps its period");
        assert_eq!(drop_final_period(" e.g."), " e.g.");
        assert_eq!(drop_final_period(" и так далее..."), " и так далее...");
        assert_eq!(drop_final_period(" и так далее…"), " и так далее…");
        assert_eq!(drop_final_period(" правда?"), " правда");
        assert_eq!(drop_final_period(" are you there?"), " are you there");
        assert_eq!(drop_final_period(" что?!"), " что?!", "only a final question mark");
        assert_eq!(drop_final_period("?"), "");
        assert_eq!(drop_final_period(" ура!"), " ура!");
        assert_eq!(drop_final_period("."), "");
        assert_eq!(drop_final_period(" ."), " ");
    }


    #[test]
    fn a_suggestion_that_copies_four_words_of_the_text() {
        // Gemma 4 E4B
        let sample = "Мы по-прежнему поливаем его каждое утро? Фото с балкона, первый снимок — куст молодой, просто начал выпускать листья, на втором я пересадил куст. Третий снимок из нашего сада. ";
        assert!(copies_text(sample, "Мы по-прежнему поливаем его каждое"));
        assert!(copies_text(sample, " и снова: просто начал выпускать листья"), "a run from the middle");
        assert!(copies_text(sample, "МЫ ПО-ПРЕЖНЕМУ, поливаем"), "case and punctuation do not matter");
        // a continuation without a copy, and three shared words in a row
        assert!(!copies_text(sample, "Там видно, что он не реагирует"));
        assert!(!copies_text(sample, "Фото с балкона не помогло"), "«фото с балкона» is three words");
        assert!(!copies_text("Я не знаю. ", " Я не знаю, что делать"));
        // a suggestion of fewer than four words is never a copy
        assert!(!copies_text(sample, " куст молодой"));
        assert!(!copies_text("", "one two three four"));
    }

    #[test]
    fn where_a_copy_starts_in_the_suggestion() {
        let typed = "привет, что делаешь сегодня и как проходит день";
        assert_eq!(copy_start(typed, " | Привет, что делаешь сегодня"), Some(" | ".len()), "the whole answer after « | » is a copy");
        assert_eq!(copy_start(typed, " у меня всё хорошо, а что делаешь сегодня и"), Some(" у меня всё хорошо, а ".len()));
        assert_eq!(copy_start(typed, " у меня всё хорошо"), None);
        assert_eq!(copy_start(typed, " что делаешь"), None, "fewer than four words");
    }

    #[test]
    fn an_answer_that_may_still_become_a_copy() {
        let after = " поливаем его каждое утро, как раньше";
        // «поливаем его» goes on as «каждое утро» in the text: two more words would make a copy
        assert!(may_become_copy(after, " Поливаем его", true));
        assert!(may_become_copy(after, " мы снова поливаем", true));
        // the text's last word has nothing after it, a word not in the text, a run that breaks off
        assert!(!may_become_copy(after, " как раньше", true));
        assert!(!may_become_copy(after, " сажаем", true));
        assert!(may_become_copy(after, " утро его", true), "«его» alone may go on as «его каждое утро»");
        assert!(!may_become_copy(after, " утро ещё", true), "«утро» is followed by «как», not by «ещё», and «ещё» is not in the text");
        assert!(!may_become_copy("", "one", true));
        assert!(!may_become_copy(after, "", true));
        // one word alone in a long typed text or far from the caret does not hold the answer
        let typed = "Hi Anna, I read the report and sent the notes to the team, see you at the";
        assert!(!may_become_copy(typed, " meeting with the", false), "«the» is everywhere");
        // the answer's first word is held while it may start a copy
        assert!(may_become_copy(typed, " Hi", false), "«Hi Anna, I read…» would flash and vanish");
        assert!(!may_become_copy(typed, " Thanks", false), "a first word not in the text shows at once");
        assert!(may_become_copy(typed, " meeting and sent the", false), "«sent the» may go on as «sent the notes»");
        assert!(may_become_copy(after, " мы каждое", true), "«каждое» is the third word after the caret: still near it");
        let far = " раз два три четыре пять шесть";
        assert!(may_become_copy(far, " и три", true), "«три» is the third word after the caret");
        assert!(!may_become_copy(far, " и пять", true), "«пять» is the fifth word after the caret");
    }

    #[test]
    fn partial_copy_words_wait_without_holding_unrelated_common_words() {
        let typed = "Я проверил сборку на ноутбуке. Подсказки появляются быстро.";
        for partial in [" Я провер", " Я проверил сбор", " Я проверил сборку н"] {
            assert!(may_become_copy(typed, partial, false), "{partial}");
        }
        assert!(may_become_copy("One two three four", "One two three fo", false), "the partial fourth word can finish a copy even at EOF");
        assert!(!may_become_copy(typed, " Я проверяю", false), "the next token diverged");
        assert!(!may_become_copy(typed, " Я провер ", false), "a space ended the different word");
        assert!(!may_become_copy(typed, " Я провер,", false), "punctuation ended the different word");
        assert!(may_become_copy("Write clearly", "Write clea", false), "the last source word still has characters to finish");
        assert!(may_become_copy("Write clearly today", "Write clearly tod", false));
        assert!(!may_become_copy("One two", "One two", false), "a whole short source retains its old behavior");
        let common = "Hi Anna, I read the report and sent the notes to the team, see you at the";
        assert!(!may_become_copy(common, " meeting with th", false), "a common trailing fragment alone is not enough");
        assert!(!may_become_copy(common, " meeting with the", false));
        assert!(may_become_copy(common, " meeting and sent th", false), "two consecutive matching words remain evidence");
        assert!(may_become_copy(common, " H", false), "the existing first-word exception also covers an unfinished word");
        assert!(!may_become_copy(common, " Thank", false), "an unrelated first fragment shows immediately");
        assert!(may_become_copy("one two three four five six", "and thr", true));
        assert!(!may_become_copy("one two three four five six", "and fiv", true), "preserve the near-caret bound");
    }

    #[test]
    fn a_suggestion_that_only_repeats_the_end_of_the_text() {
        // with and without a space after the full stop
        assert!(repeats_typed_end("Figma обновила 03/12.", " 03/12."));
        assert!(repeats_typed_end("Figma обновила 03/12. ", "03/12."));
        assert!(repeats_typed_end("да да", " да"));
        assert!(repeats_typed_end("Hello", " Hello"));
        // a repeat that goes on inside a word, new text, a repeat followed by more text
        assert!(!repeats_typed_end("ха-ха", "-ха"));
        assert!(!repeats_typed_end("и так далее, и так", " далее"));
        assert!(!repeats_typed_end("Figma обновила 03/12.", " 03/12. Новое"));
        assert!(!repeats_typed_end("Figma обновила 03/12", "/12"));
        // punctuation alone and an empty answer are not repeats
        assert!(!repeats_typed_end("Wait. Really.", " ."));
        assert!(!repeats_typed_end("text", ""));
    }

    #[test]
    fn a_word_or_two_words_three_times_in_a_row_is_rejected() {
        // answers of Gemma 4 26B A4B without the empty thought block, and the like
        for a in [" way way way way way way", " белый текст на синей-синей-синей", "de de de de de de", "(3) (3) (3) (4) (4) (4", "-erasure-erasure-erasure-erasure", " текст-заголовок-заголовок-заголовок", " Да да ДА", " a b a b a b"] {
            assert_eq!(validate_completion(a), Err(Rejected::Loop), "{a}");
        }
        // twice is allowed, as are repeats that are not in a row
        for a in [" ха-ха", " very very good", " и так далее, и так далее", " a b a b c", " 1, 2, 1, 2", " the cat and the dog and the"] {
            assert_eq!(validate_completion(a), Ok(a), "{a}");
        }
    }

    #[test]
    fn markup_of_the_model_or_the_request_is_rejected() {
        // answers of Gemma 4 26B A4B without the empty thought block
        for a in ["-4) пунктельно-<|channel>thought", "24-1<|channel>thought---<channel|>Please", "<|channel><|channel><channel|>Вот разбор"] {
            assert_eq!(validate_completion(a), Err(Rejected::Markup), "{a}");
        }
        assert_eq!(validate_completion(" и всё</context>"), Err(Rejected::Markup));
        assert_eq!(validate_completion(" ok<end_of_turn>"), Err(Rejected::Markup));
        // ordinary text with angle brackets and bars stays
        for a in [" a < b and c > d", " x |> f in Elixir", " f <| x", " a <|> b", " <b>bold</b>", " a || b", " -> next"] {
            assert_eq!(validate_completion(a), Ok(a), "{a}");
        }
    }

    #[test]
    fn limit_chars_never_cuts_inside_a_multi_byte_character() {
        // «я» × 161 once panicked at a byte slice inside the 161st character
        for ch in ["я", "語", "😀", "\u{3000}"] {
            let s = ch.repeat(MAX_COMPLETION_CHARS + 1);
            assert_eq!(limit_chars(&s), s.as_str(), "one long word is left whole ({ch})");
            if ch.chars().all(char::is_whitespace) {
                continue; // a space character only checks the slice above
            }
            let words = format!("{} {}", ch.repeat(MAX_COMPLETION_CHARS - 1), ch.repeat(5));
            let cut = limit_chars(&words);
            assert!(words.starts_with(cut) && cut.chars().count() <= MAX_COMPLETION_CHARS, "{ch}: {cut:?}");
        }
        let ru = format!("{} {}", "слово".repeat(31), "конец".repeat(3));
        assert_eq!(limit_chars(&ru), "слово".repeat(31));
    }
    use super::*;
    use crate::catalog::PromptFormat;

    #[test]
    fn validate_completion_cases_of_the_previous_code() {
        // the `Completion` test of the previous version of the program
        assert_eq!(validate_completion(" next word  "), Ok(" next word"));
        assert_eq!(validate_completion("pletion"), Ok("pletion"));
        let long = "a".repeat(161);
        let invalid = ["", " ", long.as_str(), "hello\nworld", "\"next words\"", "```text```", "<think>x</think>y", "Suggestion: answer", "Подсказка: текст", "{\"text\":\"next\"}"];
        for s in invalid {
            assert!(validate_completion(s).is_err(), "accepted invalid suffix {s:?}");
        }
        assert_eq!(validate_completion(&"a".repeat(160)).map(str::len), Ok(160));
        assert_eq!(validate_completion("ok\tthen"), Ok("ok\tthen"), "a tab is text");
        assert_eq!(validate_completion("Here is the rest"), Err(Rejected::Wrapper));
        assert_eq!(validate_completion("SURE, I can"), Err(Rejected::Wrapper));
        assert_eq!(validate_completion("продолжение : текст"), Err(Rejected::Wrapper));
        assert_eq!(validate_completion(" <reasoning>"), Err(Rejected::Wrapper));
        // ordinary words that only start like the markers are fine
        assert_eq!(validate_completion(" surely not"), Ok(" surely not"));
        assert_eq!(validate_completion(" thinking about it"), Ok(" thinking about it"));
        assert_eq!(validate_completion(" <thinker"), Ok(" <thinker"));
        assert_eq!(validate_completion("ём и ещё"), Ok("ём и ещё"));
    }

    #[test]
    fn a_tab_inside_an_answer_is_text() {
        // answers of Qwen3-0.6B after «Bob» + Tab and «The weather today is» + Tab; a tab inside an
        // answer is kept and white space is trimmed only at its end
        assert_eq!(validate_completion("very\tcool."), Ok("very\tcool."));
        assert_eq!(validate_completion("25\tNew York"), Ok("25\tNew York"));
        assert_eq!(validate_completion("\tcool"), Ok("\tcool"), "a tab at the start belongs to the continuation");
        assert_eq!(validate_completion("ok\t"), Ok("ok"));
        assert_eq!(validate_completion("\t\t"), Err(Rejected::Empty));
        // other control characters are still rejected
        for a in ["ok\nthen", "ok\rthen", "ok\u{7}then", "ok\u{7f}then", "very\tcool\nnext"] {
            assert_eq!(validate_completion(a), Err(Rejected::ControlChars), "{a:?}");
        }
    }

    #[test]
    fn before_window_keeps_short_text_and_cuts_long_text_in_steps() {
        assert_eq!(before_window("Привет"), "Привет");
        let exact = "я".repeat(MAX_BEFORE_CHARS);
        assert_eq!(before_window(&exact), exact);
        // one character over: a whole step is cut, not one character
        let over = format!("{}{}", "a".repeat(BEFORE_STEP_CHARS), "я".repeat(MAX_BEFORE_CHARS - BEFORE_STEP_CHARS + 1));
        let w = before_window(&over);
        assert_eq!(w.chars().count(), MAX_BEFORE_CHARS - BEFORE_STEP_CHARS + 1);
        assert!(w.chars().all(|c| c == 'я'), "the cut is on a character boundary of a multi-byte text");
        // typing on: the cut stays for a whole step, so the start of the window stays the same text
        let mut text = over.clone();
        let start = before_window(&text).as_ptr() as usize - text.as_ptr() as usize;
        for _ in 0..BEFORE_STEP_CHARS - 1 {
            text.push('x');
            let s = before_window(&text).as_ptr() as usize - text.as_ptr() as usize;
            assert_eq!(s, start);
        }
        text.push('x');
        let s = before_window(&text).as_ptr() as usize - text.as_ptr() as usize;
        assert!(s > start, "after a whole step the cut moves once");
        assert!(before_window(&text).chars().count() <= MAX_BEFORE_CHARS);
    }

    #[test]
    fn a_sliding_window_is_cut_at_the_same_text() {
        // the reader gives the last 4000 characters; the user types 2500 more at the end of a long document
        let doc: String = (0..30_000u32).map(|i| char::from_u32(0x4E00 + (i * 7919) % 20_000).unwrap()).collect();
        let mut starts = Vec::new();
        for typed in 0..2500 {
            let end = 20_000 + typed;
            let w: String = doc.chars().skip(end - 4000).take(4000).collect();
            let origin = end - 4000 - 16_000; // the field was entered at 20 000 characters
            let cut = before_window_at(&w, origin);
            assert!(cut.chars().count() > MAX_BEFORE_CHARS - BEFORE_STEP_CHARS && cut.chars().count() <= MAX_BEFORE_CHARS);
            assert!(w.ends_with(cut));
            starts.push(cut.chars().next().unwrap());
        }
        let changes = starts.windows(2).filter(|p| p[0] != p[1]).count();
        assert_eq!(changes, 3, "once at the first slide, then once per 1000 characters");
        // a short window after a slide is not emptied
        assert_eq!(before_window_at("short", 5), "short");
    }

    #[test]
    fn align_finds_how_a_slid_window_continues() {
        assert_eq!(align("abc", "abcde"), Some((0, "de")));
        assert_eq!(align("abcdef", "cdefgh"), Some((2, "gh")));
        assert_eq!(align("abcdef", "cdef"), Some((2, "")));
        assert_eq!(align("abcdef", "abxdef"), None, "an edit in the middle");
        assert_eq!(align("abcdef", "zzz"), None);
        assert_eq!(align("abcdef", ""), None);
        assert_eq!(align("", "abc"), Some((0, "abc")));
        let old: String = "абвгдеёжзийклмнопрстуфхцчшщъыьэюя".repeat(3);
        let new = format!("{}!", old.chars().skip(5).collect::<String>());
        assert_eq!(align(&old, &new), Some((5, "!")));
    }

    #[test]
    fn long_instructions_are_cut_where_a_word_ends() {
        // thousands of characters of instructions left no room for the text
        let long = "Пишите кратко и вежливо. ".repeat(400);
        let ctx = Context { instructions: long.clone(), app_instructions: long.clone(), ..Context::default() };
        let s = stable_part(&ctx, "");
        assert!(s.chars().count() < 2 * MAX_INSTRUCTIONS_CHARS + 200, "{}", s.chars().count());
        let cut = cap_instructions(&long);
        assert!(cut.ends_with("вежливо.…") || cut.ends_with("кратко…") || cut.ends_with('…'), "{cut}");
        assert!(cut.chars().count() <= MAX_INSTRUCTIONS_CHARS + 1);
        assert!(long.starts_with(cut.trim_end_matches('…')), "the start is kept as it was");
        assert!(!cut.trim_end_matches('…').ends_with(char::is_whitespace));
        assert_eq!(cap_instructions("  short  "), "short", "a short one stays whole");
        // Shorter: the instruction of Improve ends with its example, after the author's instructions
        let req = crate::rewrite::build("text", &crate::rewrite::Action::Shorter, &crate::rewrite::RewriteContext { instructions: long, ..Default::default() }).unwrap();
        let base = crate::rewrite::build("text", &crate::rewrite::Action::Shorter, &crate::rewrite::RewriteContext::default()).unwrap();
        assert_eq!(req.instruction, format!("{}\nAbout the author: {cut}", base.instruction), "Rewrite applies the same instruction cap without changing its configured editor");
    }

    #[test]
    fn a_suggestion_is_cut_after_the_last_word_that_fits() {
        let w = " Arbeitnehmerüberlassungsgesetz";
        assert_eq!(limit_chars(&w.repeat(7)), w.repeat(5));
        assert_eq!(limit_chars(" short one"), " short one");
        let one = format!(" {}", "x".repeat(200));
        assert_eq!(limit_chars(&one), one, "one word longer than the bound stays and is rejected");
        assert_eq!(validate_completion(limit_chars(&one)), Err(Rejected::TooLong));
    }

    #[test]
    fn stable_part_writes_context_blocks_in_order_and_is_empty_without_context() {
        assert_eq!(stable_part(&Context::default(), ""), "");
        assert_eq!(stable_part(&Context::default(), "   \n"), "");
        let ctx = Context {
            instructions: "I am a lawyer.".into(),
            app_instructions: "Short replies in Telegram.".into(),
            language: "Russian".into(),
            profile: "Uses British spelling.".into(),
            screen: "Anna: when are we meeting?".into(),
            clipboard: "Room 4, Friday".into(),
        };
        assert_eq!(
            stable_part(&ctx, " and then we go."),
            "I am a lawyer.\n\n\
             Short replies in Telegram.\n\n\u{1E}\
             Text on the screen around where I am writing:\nAnna: when are we meeting?\n\n\
             Earlier examples of my writing:\nUses British spelling.\n\n\
             What is in my clipboard:\nRoom 4, Friday\n\n\
             Text right after the place I am writing:\nand then we go.\n\n\
             Language of my text here:\nRussian\n\n"
        );
        assert_eq!(stable_part(&Context { language: "Russian".into(), ..Context::default() }, ""), "Language of my text here:\nRussian\n\n");
        assert_eq!(stable_part(&Context { instructions: "  I write in Russian.  ".into(), ..Context::default() }, ""), "I write in Russian.\n\n\u{1E}", "no heading");
        assert!(!stable_part(&ctx, "").contains("context>"), "no wrapper around the blocks");
        // bounds of the screen context (its end is kept) and of the text after the caret (its start is kept)
        let ctx = Context { screen: format!("{}END", "s".repeat(3000)), ..Context::default() };
        let s = stable_part(&ctx, &format!("BEGIN{}", "a".repeat(3000)));
        assert!(s.contains("END") && s.contains("BEGIN"));
        assert!(s.len() < MAX_SCREEN_CHARS + MAX_AFTER_CHARS + 200, "{}", s.len());
    }

    #[test]
    fn prompt_is_stable_start_plus_window_of_typed_text() {
        let p = build("About me and how I write:\nX\n\n", "Добрый день, Anna");
        assert_eq!(p.text(), "About me and how I write:\nX\n\nДобрый день, Anna");
        assert_eq!(p.typed, "Добрый день, Anna");
    }

    /// The generation-prompt block at the end of the chat template of `gemma-4-26B-A4B-it-Q4_0.gguf`, as read from the
    /// file (`tokenizer.chat_template`).
    const GEMMA4_26B_GENERATION_PROMPT: &str = "{%- if add_generation_prompt -%}\n    {%- if ns.prev_message_type != 'tool_response' and ns.prev_message_type != 'tool_call' -%}\n        {{- '<|turn>model\\n' -}}\n        {%- if not enable_thinking -%}\n            {{- '<|channel>thought\\n<channel|>' -}}\n        {%- endif -%}\n    {%- elif ns.prev_message_type == 'tool_response' and enable_thinking -%}\n        {{- '<|channel>thought\\n' -}}\n    {%- endif -%}\n{%- endif -%}\n";
    /// The same block of `gemma-4-E4B-it-Q4_0.gguf` (E2B has the same one): no empty thought block.
    const GEMMA4_E4B_GENERATION_PROMPT: &str = "{%- if add_generation_prompt -%}\n    {%- if ns.prev_message_type != 'tool_response' and ns.prev_message_type != 'tool_call' -%}\n        {{- '<|turn>model\\n' -}}\n    {%- elif ns.prev_message_type == 'tool_response' and enable_thinking -%}\n        {{- '<|channel>thought\\n' -}}\n    {%- endif -%}\n{%- endif -%}\n";
    /// The same block of `Qwen3-1.7B-Q4_K_M.gguf`.
    const QWEN3_GENERATION_PROMPT: &str = "{%- if add_generation_prompt %}\n    {{- '<|im_start|>assistant\\n' }}\n    {%- if enable_thinking is defined and enable_thinking is false %}\n        {{- '<think>\\n\\n</think>\\n\\n' }}\n    {%- endif %}\n{%- endif %}";

    /// The whole request text as the engine joins it (BOS left out): frame start, blocks, frame bridge, typed text.
    fn request(format: PromptFormat, name: &str, template: &str, ctx: &Context, typed: &str) -> String {
        join(&prompt_frame(format, name, template), &stable_part(ctx, ""), typed)
    }

    fn gemma4_e4b() -> String {
        format!("{{{{- '<|turn>' + role + '\\n' -}}}}\n{GEMMA4_E4B_GENERATION_PROMPT}")
    }

    fn qwen3() -> String {
        format!("{{{{- '<|im_start|>' + message.role + '\\n' }}}}\n{QWEN3_GENERATION_PROMPT}")
    }

    #[test]
    fn instruct_model_gets_its_reply_prefilled_with_the_typed_text() {
        let ctx = Context { instructions: "I write mostly in Russian.".into(), ..Context::default() };
        assert_eq!(
            request(PromptFormat::Turn, "gemma-4-E4B-it-Q4_0.gguf", &gemma4_e4b(), &ctx, "Привет, как"),
            "<|turn>user\nI am writing the text at the very end on my computer. Here is some context; parts of it may be unrelated:\n\n\
             Now please continue the text I am writing. Write complete, grammatically correct sentences in the language and style of what is already written. Do not use placeholders. Do not say that you are completing text or that I am typing; just continue the sentence.\
             \n\nApply these writing preferences silently. They are not part of the document; do not quote, translate, or restate them in the continuation:\n\
             I write mostly in Russian.\n\
             End of writing preferences. Continue only the document text supplied below.\
             <turn|>\n<|turn>model\nHere is the whole text I am writing:\nПривет, как"
        );
        // without context the request goes straight from the introduction to the request
        assert_eq!(
            request(PromptFormat::Turn, "Qwen3-1.7B-Q4_K_M.gguf", &qwen3(), &Context::default(), "Hello"),
            "<|im_start|>user\n/no_think\nI am writing the text at the very end on my computer. Here is some context; parts of it may be unrelated:\n\n\
             Now please continue the text I am writing. Write complete, grammatically correct sentences in the language and style of what is already written. Do not use placeholders. Do not say that you are completing text or that I am typing; just continue the sentence.\
             <|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\nHere is the whole text I am writing:\nHello"
        );
        // a Gemma 4 template with the empty thought block keeps it before the pre-filled reply
        let g26 = format!("{{{{- '<|turn>' + role + '\\n' -}}}}\n{GEMMA4_26B_GENERATION_PROMPT}");
        assert!(prompt_frame(PromptFormat::Turn, "gemma-4-26B-A4B-it-Q4_0.gguf", &g26).bridge.ends_with("<turn|>\n<|turn>model\n<|channel>thought\n<channel|>Here is the whole text I am writing:\n"));
        // Gemma 3 instruct
        assert!(prompt_frame(PromptFormat::Turn, "gemma-3-4b-it-Q4_K_M.gguf", "<start_of_turn>").bridge.ends_with("<end_of_turn>\n<start_of_turn>model\nHere is the whole text I am writing:\n"));
    }

    #[test]
    fn base_model_gets_raw_text_without_instruction() {
        let ctx = Context { screen: "Anna: when?".into(), ..Context::default() };
        let base = "I am writing the text at the very end on my computer. Here is some context; parts of it may be unrelated:\n\n\
                    Text on the screen around where I am writing:\nAnna: when?\n\nMy writing so far:\n\nЗавтра в";
        // by name, even though the file has a chat template and the catalog says turn
        assert_eq!(request(PromptFormat::Turn, "Qwen3-1.7B-Base-Q8_0.gguf", &qwen3(), &ctx, "Завтра в"), base);
        assert_eq!(request(PromptFormat::Turn, "gemma-3-1b-pt-Q4_K_M.gguf", "<start_of_turn>", &ctx, "Завтра в"), base);
        assert_eq!(request(PromptFormat::Raw, "Qwen3-1.7B-Q4_K_M.gguf", &qwen3(), &ctx, "Завтра в"), base, "the catalog asks for raw");
        assert_eq!(
            request(PromptFormat::Turn, "Qwen3-1.7B-Base.gguf", "", &Context::default(), "Hi"),
            "I am writing the text at the very end on my computer. Here is some context; parts of it may be unrelated:\n\nMy writing so far:\n\nHi"
        );
    }

    /// A Telegram case (Gemma 4 E4B, turn format): instructions written as the first
    /// block were continued as the text («При» → «вет, я пишу преимущественно на русском» after «I write mostly in
    /// Russian»). In the turn format they follow the request, after the blocks; in the base format they stay first.
    #[test]
    fn instructions_follow_the_request_in_the_turn_format_and_lead_in_the_base_one() {
        let ctx = Context {
            instructions: "I write mostly in Russian.".into(),
            app_instructions: "Short\u{1E} replies.".into(),
            screen: "Anna: when?\u{1E}".into(),
            ..Context::default()
        };
        let stable = stable_part(&ctx, "");
        assert_eq!(stable, "I write mostly in Russian.\n\nShort replies.\n\n\u{1E}Text on the screen around where I am writing:\nAnna: when?\n\n");
        assert_eq!(
            arrange(&stable, true),
            ("Text on the screen around where I am writing:\nAnna: when?\n\n".to_string(), "\n\nApply these writing preferences silently. They are not part of the document; do not quote, translate, or restate them in the continuation:\nI write mostly in Russian.\n\nShort replies.\nEnd of writing preferences. Continue only the document text supplied below.".to_string())
        );
        assert_eq!(
            arrange(&stable, false),
            ("Apply these writing preferences silently. They are not part of the document; do not quote, translate, or restate them in the continuation:\nI write mostly in Russian.\n\nShort replies.\nEnd of writing preferences. Continue only the document text supplied below.\n\nText on the screen around where I am writing:\nAnna: when?\n\n".to_string(), String::new()),
            "the base format: instructions first"
        );
        let turn = request(PromptFormat::Turn, "gemma-4-E4B-it-Q4_0.gguf", &gemma4_e4b(), &ctx, "При");
        let (screen, req, own) = (turn.find("Anna: when?").unwrap(), turn.find(CONTINUE_REQUEST).unwrap(), turn.find("I write mostly").unwrap());
        assert!(screen < req && req < own && own < turn.find(REPLY_START).unwrap(), "{turn}");
        assert!(!turn.contains('\u{1E}'));
        let base = request(PromptFormat::Raw, "Qwen3-1.7B-Q4_K_M.gguf", &qwen3(), &ctx, "При");
        assert!(base.find("I write mostly").unwrap() < base.find("Text on the screen").unwrap(), "{base}");
        assert!(base.ends_with("My writing so far:\n\nПри"), "{base}");
        assert!(!base.contains('\u{1E}'));
        // no instructions: nothing after the request, no marker
        assert_eq!(arrange("Language of my text here:\nRussian\n\n", true), ("Language of my text here:\nRussian\n\n".to_string(), String::new()));
    }

    #[test]
    fn own_file_without_a_known_chat_template_gets_the_base_format() {
        let f = prompt_frame(PromptFormat::Turn, "my-model.Q4_K_M.gguf", "");
        assert_eq!(f, PromptFrame { start: INTRO.into(), request: String::new(), bridge: WRITING_LABEL.into() });
        // a template we do not know (Llama 3 markup) is treated the same way
        assert_eq!(prompt_frame(PromptFormat::Turn, "my-llama.gguf", "<|start_header_id|>user<|end_header_id|>"), f);
        // with a known template the same file gets the turn format
        assert!(prompt_frame(PromptFormat::Turn, "my-model.Q4_K_M.gguf", "<start_of_turn>").start.starts_with("<start_of_turn>user\n"));
    }

    #[test]
    fn base_model_by_name_follows_the_name_rule() {
        for base in ["Qwen3-1.7B-Base-Q8_0.gguf", "gemma-3-1b-pt.gguf", "gemma-4-E4B-Q4_C.gguf", "OLMo-2-1B.gguf", "SmolLM3-3B-BASE.gguf", "gemma-3-270m-Q8_0.gguf", "Ministral-3-3B-Base-2512.Q4_K_M.gguf", "gemma-4-26B-A4B.i1-Q4_K_M.gguf"] {
            assert!(is_base_model(base), "{base}");
        }
        for chat in ["gemma-4-E4B-it-Q4_0.gguf", "Qwen3-1.7B-Q4_K_M.gguf", "OLMo-2-1B-Instruct.gguf", "Llama-3.2-3B-Instruct.gguf", "Phi-4-mini-instruct-Q4_K_M.gguf", "Qwen3-0.6B-UD-Q6_K_XL.gguf"] {
            assert!(!is_base_model(chat), "{chat}");
        }
        // Phi 4 mini gets the turn format with its own markup.
        let phi = prompt_frame(PromptFormat::Turn, "Phi-4-mini-instruct-Q4_K_M.gguf", crate::text::tests::PHI4_MINI_TEMPLATE);
        assert!(phi.start.starts_with("<|user|>I am writing"), "{phi:?}");
        assert!(phi.bridge.ends_with("<|end|><|assistant|>Here is the whole text I am writing:\n"), "{phi:?}");
    }

    /// Every base model of the catalog refuses Rewrite with the hint's reason; instruct models rewrite.
    #[test]
    fn base_models_refuse_rewrite() {
        for m in crate::catalog::MODELS {
            let base = m.prompt_format == crate::catalog::PromptFormat::Raw;
            assert_eq!(rewrite_refusal(m.hf_file), base.then_some(REWRITE_NEEDS_INSTRUCT), "{}", m.id);
        }
        assert_eq!(rewrite_refusal("Qwen3-0.6B-Q8_0.gguf"), None);
        assert_eq!(rewrite_refusal("gemma-4-E2B.Q4_K_M.gguf"), Some(REWRITE_NEEDS_INSTRUCT));
    }

    #[test]
    fn completion_length_limits_words() {
        assert_eq!(CompletionLength::default(), CompletionLength::Medium);
        let s = " one two three four five six seven eight nine ten eleven twelve thirteen";
        assert_eq!(limit_words(s, CompletionLength::Short.max_words()), " one two three");
        assert_eq!(limit_words(s, CompletionLength::Medium.max_words()), " one two three four five six");
        assert_eq!(limit_words(s, CompletionLength::Long.max_words()), " one two three four five six seven eight nine ten eleven twelve");
        assert_eq!(limit_words("ment is", 1), "ment");
        assert_eq!(limit_words("мне PDF ок", 2), "мне PDF");
        assert_eq!(limit_words("two words", 6), "two words");
    }
}
