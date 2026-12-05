//! A loaded model with two contexts on the same weights: one for typing suggestions, one for Rewrite. The text
//! logic is taken from `writepilot_core::text`.
//!
//! - Contexts are created with `swa_full = true`: without it a rollback deeper than about 600 tokens
//!   on Gemma 4 reports success and silently corrupts the model state.
//! - The suggestion context keeps what it has read: between keystrokes only the diverging tail is removed and the new
//!   part decoded; the logits of the prompt's last token are kept, so typing inside a word decodes nothing.
//! - If removing the tail of the sequence fails, the sequence memory is cleared and the prompt read again in full.

use std::ffi::{CString, c_char};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use writepilot_core::catalog::PromptFormat;
use writepilot_core::protocol::Alternative;
use writepilot_core::prompt;
use writepilot_core::text::{self, MAX_TOKENS, MAX_WORDS, Shown, Utf8Stream, chat_parts, common_prefix, scan_words_max, shown_part, split_tail};

use crate::ffi::{self, Api, Batch, Context, Device, Memory, Model, Pos, SeqId, Token, Vocab};

/// Devices registered by the loaded bundle.
#[derive(Clone, Debug)]
pub struct DeviceInfo {
    pub index: usize,
    /// `CUDA0`, `Vulkan1`, `CPU`.
    pub name: String,
    pub description: String,
    /// `cpu`, `gpu`, `igpu` or `accel`.
    pub kind: &'static str,
    pub free_bytes: usize,
    pub total_bytes: usize,
}

pub fn devices(api: &Api) -> Vec<DeviceInfo> {
    // SAFETY: enumeration of registered devices; indices are below ggml_backend_dev_count.
    unsafe {
        (0..(api.ggml_backend_dev_count)())
            .map(|i| {
                let d = (api.ggml_backend_dev_get)(i);
                let (mut free, mut total) = (0usize, 0usize);
                (api.ggml_backend_dev_memory)(d, &mut free, &mut total);
                DeviceInfo {
                    index: i,
                    name: ffi::cstr((api.ggml_backend_dev_name)(d)),
                    description: ffi::cstr((api.ggml_backend_dev_description)(d)),
                    kind: match (api.ggml_backend_dev_type)(d) {
                        ffi::DEVICE_TYPE_CPU => "cpu",
                        ffi::DEVICE_TYPE_GPU => "gpu",
                        ffi::DEVICE_TYPE_IGPU => "igpu",
                        _ => "accel",
                    },
                    free_bytes: free,
                    total_bytes: total,
                }
            })
            .collect()
    }
}

/// Index of the device named `name` (case-insensitive); `cpu` means no offload.
pub fn device_index(api: &Api, name: &str) -> Result<Option<usize>, String> {
    if name.eq_ignore_ascii_case("cpu") {
        return Ok(None);
    }
    let devs = devices(api);
    devs.iter().find(|d| d.name.eq_ignore_ascii_case(name)).map(|d| Some(d.index)).ok_or_else(|| {
        format!("device {name} not found; registered: {}", devs.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(", "))
    })
}

/// How the model and its two contexts are set up.
#[derive(Clone, Debug)]
pub struct ModelOptions {
    /// None = processor only, Some(i) = all layers on device i.
    pub device: Option<usize>,
    pub n_ctx: u32,
    /// Logical batch: the most tokens one `llama_decode` call reads.
    pub n_batch: u32,
    pub n_threads: i32,
}

impl Default for ModelOptions {
    fn default() -> Self {
        ModelOptions { device: None, n_ctx: 4096, n_batch: 512, n_threads: 8 }
    }
}

/// Word alternatives need one sequence per branch next to sequence 0, in one unified memory.
pub const SUGGEST_SEQUENCES: u32 = 6;
/// Most alternatives one request can ask for.
pub const MAX_ALTERNATIVES: usize = SUGGEST_SEQUENCES as usize - 1;

/// The model with its two contexts.
pub struct Loaded {
    pub suggest: Engine,
    pub rewrite: Engine,
    pub model_load: Duration,
}

/// Loads the model at `path` and creates the suggestion and the Rewrite context on it.
pub fn load(api: &'static Api, path: &Path, opts: &ModelOptions) -> Result<Loaded, String> {
    let cpath = CString::new(path.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: calls into llama.dll with parameters built from its own defaults; the device list outlives the load.
    let (model, model_load) = unsafe {
        let mut mp = (api.llama_model_default_params)();
        let mut devs: Vec<Device> = Vec::new();
        match opts.device {
            None => mp.n_gpu_layers = 0,
            Some(i) => {
                devs.push((api.ggml_backend_dev_get)(i));
                mp.n_gpu_layers = -1;
            }
        }
        devs.push(std::ptr::null_mut());
        mp.devices = devs.as_mut_ptr();
        let t = Instant::now();
        let model = (api.llama_model_load_from_file)(cpath.as_ptr(), mp);
        if model.is_null() {
            return Err(format!("llama_model_load_from_file failed for {}", path.display()));
        }
        (Rc::new(ModelHandle { api, ptr: model }), t.elapsed())
    };
    let suggest = Engine::with_model(api, model.clone(), opts, SUGGEST_SEQUENCES, true)?;
    let rewrite = Engine::with_model(api, model, opts, 1, false)?;
    Ok(Loaded { suggest, rewrite, model_load })
}

/// Counters of what happened to the memory of sequence 0 between keystrokes.
#[derive(Default, Clone, Debug)]
pub struct CacheStats {
    pub rm_calls: u64,
    pub rm_failed: u64,
    pub full_recompute: u64,
}

/// A loaded model, freed when the last context using it is dropped.
struct ModelHandle {
    api: &'static Api,
    ptr: *mut Model,
}

impl Drop for ModelHandle {
    fn drop(&mut self) {
        // SAFETY: the model was loaded once and every context made from it is already freed (each Engine frees its
        // context in its own Drop before releasing this handle).
        unsafe { (self.api.llama_model_free)(self.ptr) }
    }
}

/// Statistics of one prompt synchronisation.
#[derive(Default, Clone, Debug)]
pub struct Sync {
    pub reused: usize,
    pub decoded: usize,
}

/// One suggestion.
#[derive(Default, Clone, Debug)]
pub struct Suggestion {
    pub text: String,
    pub sync: Sync,
    pub generated: usize,
    pub first_word: Option<Duration>,
    pub total: Duration,
    /// Generation was stopped by the word callback (a newer text or a cancel arrived).
    pub stopped: bool,
}

/// One context on a loaded model: its memory, batch and the vocabulary as byte pieces.
pub struct Engine {
    api: &'static Api,
    model: Rc<ModelHandle>,
    ctx: *mut Context,
    vocab: *const Vocab,
    mem: Memory,
    pub n_vocab: usize,
    pub n_ctx: usize,
    pieces: Vec<Vec<u8>>,
    /// Tokens of the model's own markup ([`text::is_markup`]), never chosen for a suggestion.
    markup: Vec<bool>,
    eog: Vec<bool>,
    batch: Batch,
    n_batch: usize,
    n_seq: usize,
    cached: Vec<Token>,
    /// The last synchronised prompt and the logits of its last token. While the user is inside a word the prompt
    /// (text up to the previous word) does not change, so these logits are reused instead of decoding again.
    last_prompt: Vec<Token>,
    prompt_logits: Vec<f32>,
    pub cache: CacheStats,
    pub add_bos: bool,
}

impl Engine {
    fn with_model(api: &'static Api, model: Rc<ModelHandle>, opts: &ModelOptions, n_seq_max: u32, kv_unified: bool) -> Result<Engine, String> {
        // SAFETY: calls into llama.dll with parameters built from its own defaults; the model outlives the context
        // because the engine keeps its handle.
        unsafe {
            let mut cp = (api.llama_context_default_params)();
            cp.n_ctx = opts.n_ctx;
            cp.n_batch = opts.n_batch;
            cp.n_ubatch = opts.n_batch.min(512);
            cp.n_seq_max = n_seq_max;
            cp.n_threads = opts.n_threads;
            cp.n_threads_batch = opts.n_threads;
            cp.swa_full = true;
            cp.kv_unified = kv_unified;
            let ctx = (api.llama_init_from_model)(model.ptr, cp);
            if ctx.is_null() {
                return Err("llama_init_from_model failed".into());
            }
            let vocab = (api.llama_model_get_vocab)(model.ptr);
            let n_vocab = (api.llama_vocab_n_tokens)(vocab) as usize;
            let mut pieces = Vec::with_capacity(n_vocab);
            let mut eog = Vec::with_capacity(n_vocab);
            let mut markup = Vec::with_capacity(n_vocab);
            let mut buf = vec![0u8; 256];
            for tok in 0..n_vocab as Token {
                let n = (api.llama_token_to_piece)(vocab, tok, buf.as_mut_ptr() as *mut c_char, buf.len() as i32, 0, false);
                pieces.push(if n > 0 { buf[..n as usize].to_vec() } else { Vec::new() });
                markup.push(text::is_markup((api.llama_vocab_get_attr)(vocab, tok), &pieces[tok as usize]));
                eog.push((api.llama_vocab_is_eog)(vocab, tok));
            }
            let batch = (api.llama_batch_init)(opts.n_batch as i32, 0, n_seq_max as i32);
            Ok(Engine {
                api,
                model,
                ctx,
                vocab,
                mem: (api.llama_get_memory)(ctx),
                n_vocab,
                n_ctx: (api.llama_n_ctx)(ctx) as usize,
                pieces,
                markup,
                eog,
                batch,
                n_batch: opts.n_batch as usize,
                n_seq: n_seq_max as usize,
                cached: Vec::new(),
                last_prompt: Vec::new(),
                prompt_logits: Vec::new(),
                cache: CacheStats::default(),
                add_bos: (api.llama_vocab_get_add_bos)(vocab),
            })
        }
    }

    /// Model description, file size in bytes and sliding-window size.
    pub fn describe(&self) -> (String, u64, i32) {
        let mut buf = vec![0u8; 256];
        // SAFETY: buffer length passed; model pointer valid for the engine lifetime.
        unsafe {
            let n = (self.api.llama_model_desc)(self.model.ptr, buf.as_mut_ptr() as *mut c_char, buf.len());
            buf.truncate(n.max(0) as usize);
            (String::from_utf8_lossy(&buf).into_owned(), (self.api.llama_model_size)(self.model.ptr), (self.api.llama_model_n_swa)(self.model.ptr))
        }
    }

    pub fn chat_template(&self) -> String {
        // SAFETY: NULL name = default template; returned string owned by the model.
        ffi::cstr(unsafe { (self.api.llama_model_chat_template)(self.model.ptr, std::ptr::null()) })
    }

    pub fn tokenize(&self, text: &str, add_special: bool, parse_special: bool) -> Vec<Token> {
        let mut out = vec![0; text.len() + 8];
        // SAFETY: output buffer of the given length; on a negative result it is resized to the reported size.
        unsafe {
            let mut n = (self.api.llama_tokenize)(self.vocab, text.as_ptr() as *const c_char, text.len() as i32, out.as_mut_ptr(), out.len() as i32, add_special, parse_special);
            if n < 0 {
                out.resize((-n) as usize, 0);
                n = (self.api.llama_tokenize)(self.vocab, text.as_ptr() as *const c_char, text.len() as i32, out.as_mut_ptr(), out.len() as i32, add_special, parse_special);
            }
            out.truncate(n.max(0) as usize);
        }
        out
    }

    pub fn piece(&self, t: Token) -> &[u8] {
        &self.pieces[t as usize]
    }

    pub fn is_eog(&self, t: Token) -> bool {
        self.eog[t as usize]
    }

    /// The whole vocabulary as byte pieces, indexed by token, as [`text::pick`] receives it.
    pub fn pieces(&self) -> &[Vec<u8>] {
        &self.pieces
    }

    /// Which tokens are the model's markup ([`text::is_markup`]), indexed by token, as [`text::pick`] receives it.
    pub fn markup(&self) -> &[bool] {
        &self.markup
    }

    pub fn n_batch(&self) -> usize {
        self.n_batch
    }

    /// Positions held by sequence `seq` (min, max; -1 when empty).
    pub fn memory_range(&self, seq: SeqId) -> (Pos, Pos) {
        // SAFETY: memory handle of a live context.
        unsafe { ((self.api.llama_memory_seq_pos_min)(self.mem, seq), (self.api.llama_memory_seq_pos_max)(self.mem, seq)) }
    }

    pub fn cached_tokens(&self) -> &[Token] {
        &self.cached
    }

    /// Empties sequence 0 and forgets what was in it.
    pub fn reset(&mut self) {
        // SAFETY: memory handle of a live context.
        unsafe { (self.api.llama_memory_seq_rm)(self.mem, 0, -1, -1) };
        self.cached.clear();
        self.last_prompt.clear();
        self.prompt_logits.clear();
    }

    /// Waits until the work queued by the last llama_decode is finished on the device.
    pub fn synchronize(&self) {
        // SAFETY: live context.
        unsafe { (self.api.llama_synchronize)(self.ctx) }
    }

    /// Decodes `items` = (token, position, sequence, want logits) as one llama_decode call.
    pub fn decode(&mut self, items: &[(Token, Pos, SeqId, bool)]) -> Result<(), String> {
        if items.is_empty() || items.len() > self.n_batch {
            return Err(format!("decode of {} tokens with a batch of {}", items.len(), self.n_batch));
        }
        // SAFETY: the batch was allocated by llama_batch_init with n_batch slots and one seq id per slot.
        let rc = unsafe {
            for (i, &(tok, pos, seq, out)) in items.iter().enumerate() {
                *self.batch.token.add(i) = tok;
                *self.batch.pos.add(i) = pos;
                *self.batch.n_seq_id.add(i) = 1;
                **self.batch.seq_id.add(i) = seq;
                *self.batch.logits.add(i) = out as i8;
            }
            self.batch.n_tokens = items.len() as i32;
            (self.api.llama_decode)(self.ctx, self.batch)
        };
        if rc != 0 { Err(format!("llama_decode returned {rc}")) } else { Ok(()) }
    }

    /// Logits of output `i` of the last decode (-1 = last output).
    pub fn logits(&self, i: i32) -> &[f32] {
        // SAFETY: llama.cpp keeps n_vocab floats per output until the next decode; checked for NULL.
        unsafe {
            let p = (self.api.llama_get_logits_ith)(self.ctx, i);
            assert!(!p.is_null(), "no logits for output {i}");
            std::slice::from_raw_parts(p, self.n_vocab)
        }
    }

    /// Brings sequence 0 to `tokens`: keeps the common prefix with what is already in memory (when `reuse`), removes
    /// the diverging tail and decodes only the new part, `on_chunk` after each batch. Afterwards the logits of the
    /// last token are available in [`Engine::prompt_logits`].
    pub fn sync(&mut self, tokens: &[Token], reuse: bool, on_chunk: &mut dyn FnMut()) -> Result<Sync, String> {
        if tokens.is_empty() {
            return Err("empty prompt".into());
        }
        if tokens.len() >= self.n_ctx {
            return Err(format!("prompt of {} tokens does not fit the context of {}", tokens.len(), self.n_ctx));
        }
        if reuse && tokens == self.last_prompt.as_slice() && self.cached.starts_with(tokens) {
            if self.cached.len() > tokens.len() {
                self.cache.rm_calls += 1;
                // SAFETY: memory handle of a live context.
                if !unsafe { (self.api.llama_memory_seq_rm)(self.mem, 0, tokens.len() as Pos, -1) } {
                    self.cache.rm_failed += 1;
                    return self.recompute(tokens, on_chunk);
                }
                self.cached.truncate(tokens.len());
            }
            return Ok(Sync { reused: tokens.len(), decoded: 0 });
        }
        if !reuse {
            return self.recompute(tokens, on_chunk);
        }
        let mut keep = common_prefix(&self.cached, tokens);
        if keep == tokens.len() {
            keep -= 1; // the last token must be decoded again to get its logits
        }
        if keep < self.cached.len() {
            self.cache.rm_calls += 1;
            // SAFETY: memory handle of a live context.
            if !unsafe { (self.api.llama_memory_seq_rm)(self.mem, 0, keep as Pos, -1) } {
                self.cache.rm_failed += 1;
                return self.recompute(tokens, on_chunk);
            }
            self.cached.truncate(keep);
        }
        self.decode_from(tokens, keep, on_chunk)
    }

    /// Clears sequence 0 and reads `tokens` from the start.
    fn recompute(&mut self, tokens: &[Token], on_chunk: &mut dyn FnMut()) -> Result<Sync, String> {
        // SAFETY: memory handle of a live context.
        unsafe { (self.api.llama_memory_seq_rm)(self.mem, 0, -1, -1) };
        self.cached.clear();
        self.cache.full_recompute += 1;
        self.decode_from(tokens, 0, on_chunk)
    }

    fn decode_from(&mut self, tokens: &[Token], keep: usize, on_chunk: &mut dyn FnMut()) -> Result<Sync, String> {
        let new = &tokens[keep..];
        self.last_prompt.clear();
        for (ci, chunk) in new.chunks(self.n_batch).enumerate() {
            let base = keep + ci * self.n_batch;
            let last_chunk = base + chunk.len() == tokens.len();
            let items: Vec<_> = chunk.iter().enumerate().map(|(j, &tok)| (tok, (base + j) as Pos, 0, last_chunk && j + 1 == chunk.len())).collect();
            if let Err(e) = self.decode(&items) {
                // the memory holds an unknown part of this chunk: forget everything rather than trust it
                self.reset();
                return Err(e);
            }
            self.cached.extend_from_slice(chunk);
            if !last_chunk {
                self.synchronize();
                on_chunk();
            }
        }
        self.prompt_logits = self.logits(-1).to_vec();
        self.last_prompt = tokens.to_vec();
        Ok(Sync { reused: keep, decoded: new.len() })
    }

    /// Logits of the last token of the prompt given to the last `sync`.
    pub fn prompt_logits(&self) -> &[f32] {
        &self.prompt_logits
    }

    /// Appends one token to sequence 0 and computes its logits.
    pub fn push(&mut self, tok: Token) -> Result<(), String> {
        let pos = self.cached.len() as Pos;
        if self.cached.len() + 1 >= self.n_ctx {
            return Err("context full".into());
        }
        self.decode(&[(tok, pos, 0, true)])?;
        self.cached.push(tok);
        Ok(())
    }

    /// Suggestion for the text typed so far, without context blocks and with the default word limit. `head` = constant
    /// parts of the prompt ([`head`]).
    pub fn suggest(&mut self, head: &Head, typed: &str, reuse: bool) -> Result<Suggestion, String> {
        self.suggest_with(head, "", typed, MAX_WORDS, reuse, &mut |_| true, &mut || {})
    }

    /// Tokens of a suggestion prompt: the start of `head`, the per-field `stable` context blocks around the request of
    /// `head` ([`prompt::arrange`]: the user's instructions after it in the turn format) and the bridge of
    /// `head` (never cut), and as much of the end of `typed` (without its rolled-back tail) as fits with `reserve`
    /// positions for the output ([`text::fit_prompt`]). The blocks and the typed text are plain text: markup of special
    /// tokens inside them is not interpreted.
    pub fn suggestion_prompt(&self, head: &Head, stable: &str, typed: &str, reserve: usize) -> Result<Vec<Token>, String> {
        let (before, after) = prompt::arrange(stable, !head.request.is_empty());
        let mut stable = self.tokenize(&before, false, false);
        stable.extend_from_slice(&head.request);
        stable.extend(self.tokenize(&after, false, false));
        stable.extend_from_slice(&head.bridge);
        text::fit_prompt(&head.start, &stable, &self.tokenize(typed, false, false), self.n_ctx, reserve).ok_or_else(|| {
            format!("the context of {} leaves no room for text after {} prompt tokens and {reserve} for the output", self.n_ctx, head.start.len() + stable.len())
        })
    }

    /// `suggest` after a `stable` start, stopping after `max_words` words, that calls `on_word` with the suggestion so
    /// far each time one more word is finished (generation stops when it returns false) and `on_chunk` between
    /// batches of a long prompt.
    #[allow(clippy::too_many_arguments)]
    pub fn suggest_with(
        &mut self,
        head: &Head,
        stable: &str,
        typed: &str,
        max_words: usize,
        reuse: bool,
        on_word: &mut dyn FnMut(&str) -> bool,
        on_chunk: &mut dyn FnMut(),
    ) -> Result<Suggestion, String> {
        let start = Instant::now();
        let max_words = max_words.max(1);
        let budget = text::token_budget(max_words);
        let (prefix, healed) = split_tail(typed);
        let prompt = self.suggestion_prompt(head, stable, prefix, budget)?;
        if prompt.is_empty() {
            return Err("empty prompt: the model adds no BOS and nothing is typed".into());
        }
        let sync = self.sync(&prompt, reuse, on_chunk)?;
        let healed = healed.as_bytes();
        let mut generated: Vec<u8> = Vec::new();
        let mut first_word = None;
        let mut out = String::new();
        let (mut n, mut shown_words, mut stopped) = (0, 0, false);
        while n < budget {
            let logits = if n == 0 { self.prompt_logits() } else { self.logits(-1) };
            let Some(tok) = text::pick(logits, &self.pieces, &self.markup, healed, &generated) else { break };
            let tok = tok as Token;
            if self.is_eog(tok) || self.pieces[tok as usize].is_empty() {
                break;
            }
            generated.extend_from_slice(&self.pieces[tok as usize]);
            n += 1;
            let s = String::from_utf8_lossy(shown_part(&generated, healed));
            let (words, sentence_end, cut) = scan_words_max(&s, max_words);
            if first_word.is_none() && words >= 1 {
                first_word = Some(start.elapsed());
            }
            out = s[..cut].to_string();
            if words > shown_words {
                shown_words = words;
                if !on_word(&out) {
                    stopped = true;
                    break;
                }
            }
            if words >= max_words || sentence_end || n == budget {
                break;
            }
            self.push(tok)?;
        }
        let total = start.elapsed();
        if first_word.is_none() && out.chars().any(text::is_word_char) {
            first_word = Some(total); // generation stopped: the started word is final
        }
        Ok(Suggestion { text: out, sync, generated: n, first_word, total, stopped })
    }

    /// Next-word alternatives from the end of `typed` (a word boundary) after the per-field `stable` start: the `k`
    /// most likely word-starting tokens, each continued greedily to the end of its word, all branches in one
    /// llama_decode per step through sequence copies. Most likely first. The prompt is built as a suggestion's
    /// ([`Engine::suggestion_prompt`]): `stable` is never cut, only the start of `typed` is, and the tokens are the
    /// same as the suggestion's, so the prompt it has read is reused.
    pub fn alternatives(&mut self, head: &Head, stable: &str, typed: &str, k: usize, on_chunk: &mut dyn FnMut()) -> Result<Vec<Alternative>, String> {
        if k == 0 || k >= self.n_seq {
            return Err(format!("{k} alternatives asked, this context has room for 1 to {}", self.n_seq - 1));
        }
        // every branch adds up to MAX_TOKENS cells of the same memory
        let prompt = self.suggestion_prompt(head, stable, typed, k * MAX_TOKENS)?;
        self.sync(&prompt, true, on_chunk)?;
        let n = prompt.len();
        let first = self.prompt_logits().to_vec();
        let lse = text::log_sum_exp(&first);
        let mut order: Vec<usize> = (0..self.n_vocab).filter(|&i| text::starts_word(&self.pieces[i])).collect();
        order.sort_by(|&a, &b| first[b].total_cmp(&first[a]));
        order.truncate(k);
        let mut words: Vec<(Vec<u8>, f64, bool)> = order.iter().map(|&i| (self.pieces[i].clone(), (first[i] - lse) as f64, false)).collect();
        // branches live in sequences 1..=k, copied from the prompt in sequence 0
        // SAFETY: memory handle of a live context; sequence ids are below n_seq_max.
        unsafe {
            for s in 1..=words.len() {
                (self.api.llama_memory_seq_cp)(self.mem, 0, s as SeqId, -1, -1);
            }
        }
        let mut toks: Vec<Token> = order.iter().map(|&i| i as Token).collect();
        let mut result = Ok(());
        for step in 0..MAX_TOKENS {
            let live: Vec<usize> = (0..words.len()).filter(|&b| !words[b].2).collect();
            if live.is_empty() {
                break;
            }
            let items: Vec<_> = live.iter().map(|&b| (toks[b], (n + step) as Pos, (b + 1) as SeqId, true)).collect();
            if let Err(e) = self.decode(&items) {
                result = Err(e);
                break;
            }
            for (out, &b) in live.iter().enumerate() {
                let lg = self.logits(out as i32);
                let next = text::argmax(lg);
                if self.is_eog(next as Token) || !text::continues_word(&self.pieces[next]) {
                    words[b].2 = true;
                } else {
                    words[b].1 += (lg[next] - text::log_sum_exp(lg)) as f64;
                    words[b].0.extend_from_slice(&self.pieces[next]);
                    toks[b] = next as Token;
                }
            }
        }
        // SAFETY: as above.
        unsafe {
            for s in 1..=words.len() {
                (self.api.llama_memory_seq_rm)(self.mem, s as SeqId, -1, -1);
            }
        }
        result?;
        Ok(words.into_iter().map(|(w, lp, _)| Alternative { word: String::from_utf8_lossy(&w).trim().to_string(), probability: lp.exp() }).collect())
    }
}

impl Engine {
    /// Log probabilities of each of `words` as the text right after `typed` (the field text up to a misspelled word)
    /// under the per-field `stable` start: the sum over the word's tokens, the space before it
    /// included as in the text, plus the log probability that the word ends there (the next
    /// token does not continue it), without which a shorter candidate («automatic») always beats a longer one
    /// («automatically»). The prompt is a suggestion's ([`Engine::suggestion_prompt`]), so the prompt already read is
    /// reused; all words in one llama_decode, each in its own sequence copied from the prompt, as [`Engine::alternatives`].
    pub fn score(&mut self, head: &Head, stable: &str, typed: &str, words: &[String], on_chunk: &mut dyn FnMut()) -> Result<Vec<f64>, String> {
        if words.is_empty() || words.len() >= self.n_seq {
            return Err(format!("{} words to score, this context has room for 1 to {}", words.len(), self.n_seq - 1));
        }
        if words.iter().any(|w| w.trim().is_empty()) {
            return Err("an empty word to score".into());
        }
        // the spaces before the word belong to it, as a word token carries its leading space
        let context = typed.trim_end_matches(char::is_whitespace);
        let space = &typed[context.len()..];
        let toks: Vec<Vec<Token>> = words.iter().map(|w| self.tokenize(&format!("{space}{w}"), false, false)).collect();
        let total: usize = toks.iter().map(Vec::len).sum();
        if total > self.n_batch {
            return Err(format!("{total} tokens to score do not fit a batch of {}", self.n_batch));
        }
        let prompt = self.suggestion_prompt(head, stable, context, total)?;
        self.sync(&prompt, true, on_chunk)?;
        let n = prompt.len();
        let first = self.prompt_logits().to_vec();
        let first_lse = text::log_sum_exp(&first);
        // SAFETY: memory handle of a live context; sequence ids are below n_seq_max.
        unsafe {
            for s in 1..=words.len() {
                (self.api.llama_memory_seq_cp)(self.mem, 0, s as SeqId, -1, -1);
            }
        }
        let mut items = Vec::with_capacity(total);
        for (b, t) in toks.iter().enumerate() {
            items.extend(t.iter().enumerate().map(|(j, &tok)| (tok, (n + j) as Pos, (b + 1) as SeqId, true)));
        }
        let result = self.decode(&items).map(|()| {
            let mut out = 0;
            toks.iter()
                .map(|t| {
                    let mut lp = (first[t[0] as usize] - first_lse) as f64;
                    for j in 0..t.len() {
                        let lg = self.logits(out as i32);
                        out += 1;
                        let lse = text::log_sum_exp(lg);
                        if j + 1 < t.len() {
                            lp += (lg[t[j + 1] as usize] - lse) as f64;
                        } else {
                            let goes_on: f64 = (0..self.n_vocab).filter(|&i| text::continues_word(&self.pieces[i])).map(|i| ((lg[i] - lse) as f64).exp()).sum();
                            lp += (1.0 - goes_on).max(1e-9).ln();
                        }
                    }
                    lp
                })
                .collect()
        });
        // SAFETY: as above.
        unsafe {
            for s in 1..=words.len() {
                (self.api.llama_memory_seq_rm)(self.mem, s as SeqId, -1, -1);
            }
        }
        result
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: handles created in with_model and freed exactly once here; the model is freed by its handle afterwards.
        unsafe {
            (self.api.llama_batch_free)(self.batch);
            (self.api.llama_free)(self.ctx);
        }
    }
}

/// What happened on one keystroke.
pub enum Key {
    /// The typed letter was the next letter of the shown suggestion: it is shortened, the model is not called.
    Skipped(String),
    Suggested(Suggestion),
}

/// Keystroke handling: the shown suggestion is reused when the user types its next letter.
#[derive(Default)]
pub struct Session {
    pub shown: Shown,
    pub model_calls: usize,
    pub skipped: usize,
}

impl Session {
    pub fn key(&mut self, engine: &mut Engine, head: &Head, typed: &str) -> Result<Key, String> {
        if let Some(rest) = self.shown.advance(typed) {
            self.skipped += 1;
            return Ok(Key::Skipped(rest));
        }
        self.model_calls += 1;
        let s = engine.suggest(head, typed, true)?;
        self.shown.show(&s.text);
        Ok(Key::Suggested(s))
    }
}

/// Constant parts of a suggestion prompt around the per-field context blocks and the typed text:
/// `start` = BOS and [`prompt::PromptFrame::start`], `request` = [`prompt::PromptFrame::request`] (empty in the base
/// format), `bridge` = [`prompt::PromptFrame::bridge`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Head {
    pub start: Vec<Token>,
    pub request: Vec<Token>,
    pub bridge: Vec<Token>,
    /// Why this model does not rewrite ([`prompt::rewrite_refusal`]): a Rewrite is answered with it and not started.
    pub rewrite_refusal: Option<&'static str>,
}

/// The constant parts of the suggestion prompt of the model whose file is named `name`: the base format (raw text)
/// for a base model, a model without a chat template we know or `Raw` in the catalog, otherwise the turn format with
/// the model's reply pre-filled ([`prompt::prompt_frame`]).
pub fn head(engine: &Engine, format: PromptFormat, name: &str) -> Head {
    let frame = prompt::prompt_frame(format, name, &engine.chat_template());
    let mut start = engine.tokenize("", true, false);
    start.extend(engine.tokenize(&frame.start, false, true));
    Head {
        start,
        request: engine.tokenize(&frame.request, false, true),
        bridge: engine.tokenize(&frame.bridge, false, true),
        rewrite_refusal: prompt::rewrite_refusal(name),
    }
}

/// Rewrite prompt: a user turn with the instruction and the text; the model's reply is the rewritten text.
pub fn rewrite_prompt(engine: &Engine, instruction: &str, text: &str) -> Result<Vec<Token>, String> {
    let (open, close) = chat_parts(&engine.chat_template()).ok_or("no known chat template in this model for the Rewrite prompt")?;
    let mut p = engine.tokenize("", true, false);
    p.extend(engine.tokenize(open, false, true));
    // the user's instruction and text are plain text: special-token markup inside them is not interpreted
    p.extend(engine.tokenize(&format!("{instruction}\n\n{text}"), false, false));
    p.extend(engine.tokenize(close, false, true));
    Ok(p)
}

/// What one Rewrite step produced.
#[derive(Debug, PartialEq)]
pub enum Step {
    /// A portion of the prompt was read.
    Prompt,
    /// One more output token; the text that became complete with it (possibly empty).
    Text(String),
    /// The Rewrite is complete; the last piece of text (possibly empty).
    Finished(String),
    /// The Rewrite reached its bound of new tokens before the model ended its turn: the variant is cut off and must
    /// not replace the text (`portion::VARIANT_CUT`); the last piece of text (possibly empty).
    Bound(String),
}

/// A Rewrite computed in portions in sequence 0 of the Rewrite context: the
/// prompt in chunks of `portion` tokens, then one output token per step. Between steps the worker checks its queue,
/// so a suggestion waits at most for one portion and a cancel takes effect at the next boundary.
pub struct RewriteJob {
    prompt: Vec<Token>,
    portion: usize,
    max_new: usize,
    read: usize,
    out: Vec<Token>,
    started: bool,
    finished: bool,
    utf8: Utf8Stream,
    text: String,
}

impl RewriteJob {
    pub fn new(engine: &Engine, prompt: Vec<Token>, portion: usize, max_new: usize) -> Result<RewriteJob, String> {
        if prompt.is_empty() {
            return Err("empty Rewrite prompt".into());
        }
        let max_new = writepilot_core::portion::rewrite_room(prompt.len(), max_new, engine.n_ctx)?;
        let portion = portion.clamp(1, engine.n_batch);
        Ok(RewriteJob { prompt, portion, max_new, read: 0, out: Vec::new(), started: false, finished: false, utf8: Utf8Stream::default(), text: String::new() })
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    pub fn in_prompt(&self) -> bool {
        self.read < self.prompt.len()
    }

    /// The whole text produced so far.
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn tokens(&self) -> usize {
        self.out.len()
    }

    /// Computes one portion and waits for the device to finish it.
    pub fn step(&mut self, e: &mut Engine) -> Result<Step, String> {
        if self.finished {
            return Ok(Step::Finished(String::new()));
        }
        if self.max_new == 0 {
            // nothing may be produced: the Rewrite is complete without computing
            self.finished = true;
            return Ok(Step::Finished(String::new()));
        }
        if !self.started {
            e.reset();
            self.started = true;
        }
        let r = self.compute(e);
        if r.is_err() {
            self.finished = true;
            e.reset();
        }
        r
    }

    fn compute(&mut self, e: &mut Engine) -> Result<Step, String> {
        let token = if self.in_prompt() {
            let end = (self.read + self.portion).min(self.prompt.len());
            let last = self.prompt.len();
            let items: Vec<_> = (self.read..end).map(|i| (self.prompt[i], i as Pos, 0, i + 1 == last)).collect();
            e.decode(&items)?;
            self.read = end;
            if end < last {
                e.synchronize();
                return Ok(Step::Prompt);
            }
            text::argmax(e.logits(-1)) as Token
        } else {
            let pos = (self.prompt.len() + self.out.len() - 1) as Pos;
            let last = self.out[self.out.len() - 1];
            e.decode(&[(last, pos, 0, true)])?;
            text::argmax(e.logits(-1)) as Token
        };
        if e.is_eog(token) {
            return Ok(self.finish(e));
        }
        self.out.push(token);
        let piece = self.utf8.push(e.piece(token));
        self.text.push_str(&piece);
        if self.out.len() >= self.max_new {
            let mut rest = piece;
            rest.push_str(&self.finish_text());
            self.release(e);
            return Ok(Step::Bound(rest));
        }
        Ok(Step::Text(piece))
    }

    fn finish_text(&mut self) -> String {
        let rest = self.utf8.finish();
        self.text.push_str(&rest);
        rest
    }

    fn finish(&mut self, e: &mut Engine) -> Step {
        let rest = self.finish_text();
        self.release(e);
        Step::Finished(rest)
    }

    fn release(&mut self, e: &mut Engine) {
        self.finished = true;
        e.reset();
        e.synchronize();
    }

    /// Stops the Rewrite (Esc): its memory is released, the device is idle when this returns.
    pub fn cancel(&mut self, e: &mut Engine) {
        self.release(e);
    }
}
