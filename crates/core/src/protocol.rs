//! Messages between the engine client and the engine worker process. One JSON object per line, the variant in field `t`.
//!
//! - The worker's first message is [`WorkerMsg::Hello`] with [`PROTOCOL_VERSION`]; a client that expects another
//!   version refuses the worker (an application update while an old worker still runs).
//! - Then [`WorkerMsg::Ready`] after the model is loaded and warmed up.
//! - Every request ([`ClientMsg::Text`], [`ClientMsg::Alts`], [`ClientMsg::Rewrite`]) gets exactly one terminal
//!   message: `done`, `superseded`, `cancelled` or `error` ([`WorkerMsg::terminal`]). Streamed parts (`word` of a
//!   suggestion, `token` of a Rewrite, `alts` of the alternatives) come before it.
//! - `alive` is sent between portions of a long computation, so the client can tell a busy worker from a hung one.
//!
//! The text of the user travels only through the channel; nothing here writes it anywhere else.

use serde::{Deserialize, Serialize};

/// Version of this message set. Change it with every incompatible change of the messages below.
pub const PROTOCOL_VERSION: u32 = 4;

/// Client -> worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientMsg {
    /// Suggestion for the text typed so far. `stable` is the per-field start of the prompt (instructions, context,
    /// text after the caret): it is never cut, only the start of `typed` is when the context is short.
    /// The suggestion stops after `max_words` words («Maximum Completion Length»). A newer `text` supersedes every
    /// older one: the older generation stops at the next word boundary and ends with `superseded`.
    /// Version 2: `stable` and `max_words` added.
    Text { id: u64, stable: String, typed: String, max_words: u32 },
    /// Next-word alternatives at the end of `typed`, which ends at a word boundary (Word Alternatives).
    /// `stable` is the same per-field start as in `text` and is never cut either: only the start of `typed` is, so
    /// the alternatives are weighed under the same instructions and context as the suggestion and share its cached
    /// prompt. Version 3: `stable` added (it used to travel glued to the front of `typed`, where a long text cut it
    /// first).
    Alts { id: u64, stable: String, typed: String, count: u32 },
    /// Log probabilities of each of `words` as the text right after `typed` (the field text up to the misspelled
    /// word) under the same `stable` start as a suggestion: the typed word first, then its candidates.
    /// A newer `score` supersedes an older one. Version 4.
    Score { id: u64, stable: String, typed: String, words: Vec<String> },
    /// Rewrite of `text` following `instruction`, streamed token by token, at most `max_tokens` tokens.
    Rewrite { id: u64, instruction: String, text: String, max_tokens: u32 },
    /// Stops request `id` at the next portion boundary; it ends with `cancelled`.
    Cancel { id: u64 },
}

/// What the worker reports when it is ready to serve requests.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadyInfo {
    /// llama.cpp device name (`CUDA0`, `Vulkan1`) or `cpu`.
    pub device: String,
    pub gpu: bool,
    pub model_load_ms: f64,
    pub warmup_ms: f64,
    /// Prompt reading speed of the Rewrite context measured at warm-up (tokens per second).
    pub prompt_tokens_per_s: f64,
    /// Longest single uninterruptible computation seen at warm-up: one full batch of prompt reading.
    pub max_chunk_ms: f64,
    /// Size of one Rewrite prompt portion chosen from the measured speed (`portion::rewrite_portion`).
    pub portion_tokens: u32,
    pub n_ctx: u32,
}

/// One next-word alternative with its probability under the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Alternative {
    pub word: String,
    pub probability: f64,
}

/// Worker -> client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum WorkerMsg {
    Hello { version: u32, pid: u32 },
    Ready(ReadyInfo),
    /// The suggestion of request `id` so far, sent each time one more word is finished.
    Word { id: u64, text: String },
    /// Next piece of text of Rewrite `id` (complete UTF-8, possibly several tokens' worth).
    Token { id: u64, text: String },
    /// The alternatives of request `id`, most likely first.
    Alts { id: u64, words: Vec<Alternative> },
    /// The scores of request `id`, one per word in its order (natural log; `done` follows).
    Scores { id: u64, logprobs: Vec<f64> },
    /// The worker is busy with request `id` and alive.
    Alive { id: u64 },
    /// Request finished normally: the final suggestion or the whole Rewrite text (empty for alternatives).
    Done { id: u64, text: String },
    Superseded { id: u64 },
    Cancelled { id: u64 },
    /// `id` is None for a failure that belongs to no request (the model did not load).
    Error { id: Option<u64>, message: String },
}

/// How a request ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Outcome {
    Done { text: String },
    Superseded,
    Cancelled,
    Error(String),
}

impl WorkerMsg {
    /// The request and its outcome if this is a terminal message.
    pub fn terminal(&self) -> Option<(u64, Outcome)> {
        match self {
            WorkerMsg::Done { id, text } => Some((*id, Outcome::Done { text: text.clone() })),
            WorkerMsg::Superseded { id } => Some((*id, Outcome::Superseded)),
            WorkerMsg::Cancelled { id } => Some((*id, Outcome::Cancelled)),
            WorkerMsg::Error { id: Some(id), message } => Some((*id, Outcome::Error(message.clone()))),
            _ => None,
        }
    }
}

/// One message as a line without the line break.
pub fn encode<T: Serialize>(msg: &T) -> String {
    serde_json::to_string(msg).expect("protocol messages always serialize")
}

/// Parses one line. The error names the problem but never repeats the line: it may contain the user's text.
pub fn decode<'a, T: Deserialize<'a>>(line: &'a str) -> Result<T, String> {
    serde_json::from_str(line).map_err(|e| format!("bad message of {} bytes: {} at column {}", line.len(), e.classify_name(), e.column()))
}

trait ClassifyName {
    fn classify_name(&self) -> &'static str;
}

impl ClassifyName for serde_json::Error {
    fn classify_name(&self) -> &'static str {
        match self.classify() {
            serde_json::error::Category::Io => "io error",
            serde_json::error::Category::Syntax => "syntax error",
            serde_json::error::Category::Data => "unexpected content",
            serde_json::error::Category::Eof => "unexpected end",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_messages_round_trip_with_unicode() {
        let msgs = [
            ClientMsg::Text { id: 7, stable: "<context>\nAbout the writer: врач\n</context>\n\n".into(), typed: "Привет, \"мир\"\nновая строка".into(), max_words: 12 },
            ClientMsg::Alts { id: 8, stable: "<context>\nAbout the writer: врач\n</context>\n\n".into(), typed: "Добрый день,".into(), count: 5 },
            ClientMsg::Rewrite { id: 9, instruction: "Fix it".into(), text: "текст с ошибкой".into(), max_tokens: 300 },
            ClientMsg::Cancel { id: 9 },
            ClientMsg::Score { id: 10, stable: "s".into(), typed: "It saves ".into(), words: vec!["automaticly".into(), "automatically".into()] },
        ];
        for m in msgs {
            let line = encode(&m);
            assert!(!line.contains('\n'), "one message per line: {line}");
            assert_eq!(decode::<ClientMsg>(&line).unwrap(), m);
        }
        assert_eq!(encode(&ClientMsg::Cancel { id: 3 }), r#"{"t":"cancel","id":3}"#);
        assert_eq!(
            encode(&ClientMsg::Text { id: 1, stable: "s".into(), typed: "t".into(), max_words: 12 }),
            r#"{"t":"text","id":1,"stable":"s","typed":"t","max_words":12}"#
        );
        // a version 1 message (no stable part, no word limit) is refused, not read with made-up values
        assert!(decode::<ClientMsg>(r#"{"t":"text","id":1,"typed":"t"}"#).is_err());
    }

    #[test]
    fn worker_messages_round_trip() {
        let ready = ReadyInfo {
            device: "CUDA0".into(),
            gpu: true,
            model_load_ms: 1050.0,
            warmup_ms: 190.5,
            prompt_tokens_per_s: 9000.0,
            max_chunk_ms: 40.0,
            portion_tokens: 128,
            n_ctx: 4096,
        };
        let msgs = [
            WorkerMsg::Hello { version: PROTOCOL_VERSION, pid: 42 },
            WorkerMsg::Ready(ready),
            WorkerMsg::Word { id: 1, text: "мо и".into() },
            WorkerMsg::Token { id: 2, text: "Здравствуйте".into() },
            WorkerMsg::Alts { id: 3, words: vec![Alternative { word: "как".into(), probability: 0.32 }] },
            WorkerMsg::Alive { id: 2 },
            WorkerMsg::Scores { id: 3, logprobs: vec![-21.5, -7.25] },
            WorkerMsg::Done { id: 1, text: "мо и до".into() },
            WorkerMsg::Superseded { id: 1 },
            WorkerMsg::Cancelled { id: 2 },
            WorkerMsg::Error { id: None, message: "model did not load".into() },
            WorkerMsg::Error { id: Some(5), message: "llama_decode returned 1".into() },
        ];
        for m in msgs {
            assert_eq!(decode::<WorkerMsg>(&encode(&m)).unwrap(), m);
        }
        let hello = encode(&WorkerMsg::Hello { version: 1, pid: 42 });
        assert_eq!(hello, r#"{"t":"hello","version":1,"pid":42}"#);
    }

    #[test]
    fn terminal_messages_are_exactly_the_four_endings() {
        assert_eq!(WorkerMsg::Done { id: 1, text: "x".into() }.terminal(), Some((1, Outcome::Done { text: "x".into() })));
        assert_eq!(WorkerMsg::Superseded { id: 2 }.terminal(), Some((2, Outcome::Superseded)));
        assert_eq!(WorkerMsg::Cancelled { id: 3 }.terminal(), Some((3, Outcome::Cancelled)));
        assert_eq!(WorkerMsg::Error { id: Some(4), message: "e".into() }.terminal(), Some((4, Outcome::Error("e".into()))));
        assert_eq!(WorkerMsg::Error { id: None, message: "e".into() }.terminal(), None);
        assert_eq!(WorkerMsg::Word { id: 1, text: "a".into() }.terminal(), None);
        assert_eq!(WorkerMsg::Token { id: 1, text: "a".into() }.terminal(), None);
        assert_eq!(WorkerMsg::Alive { id: 1 }.terminal(), None);
        assert_eq!(WorkerMsg::Alts { id: 1, words: vec![] }.terminal(), None);
    }

    #[test]
    fn decode_error_does_not_echo_the_text() {
        let secret = r#"{"t":"text","id":1,"stable":"","typed":"password hunter2"#;
        let err = decode::<ClientMsg>(secret).unwrap_err();
        assert!(!err.contains("hunter2"), "{err}");
        let err = decode::<ClientMsg>(r#"{"t":"nope","typed":"hunter2"}"#).unwrap_err();
        assert!(!err.contains("hunter2"), "{err}");
    }
}
