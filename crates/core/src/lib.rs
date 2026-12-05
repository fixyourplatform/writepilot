//! WritePilot logic that does not depend on Windows.
//!
//! - [`hardware`]: description of the machine (data only; detection lives in `writepilot-engine`).
//! - [`catalog`]: models and llama.cpp library bundles with verified addresses, sizes and sha256.
//! - [`select`]: accelerator order, memory fit, candidate list and the final choice from speed probes.
//! - [`bundle`]: unpacking a llama.cpp library bundle (zip) so that a half-unpacked one never looks ready.
//! - [`download`]: resumable, verified file download.
//! - [`fetch`]: what must be on disk for a machine and a model, and getting it with repeats and progress events.
//! - [`setup`]: the choice on the machine from bundle probes, memory and speed probes, with the speed cache.
//! - [`protocol`]: messages between the engine client and its worker process.
//! - [`text`]: suggestion text logic: rolling back the unfinished word, token choice under typed letters, word count.
//! - [`supervisor`]: state machine supervising the worker process (restart, hang, accelerator step-down).
//! - [`portion`]: size of one Rewrite prompt portion.
//! - [`agent`]: the prompt of an AI agent (Claude Code, Codex, OpenCode, Copilot CLI) on a terminal screen.
//! - [`apps`]: default class of an application by its executable (terminal, code editor, password manager).
//! - [`keys`]: physical key bindings, the snapshot of keys to swallow and the hook-side gate.
//! - [`prompt`]: suggestion request layout that keeps the cache, completion length, check of the model's answer.
//! - [`rules`]: per-app and per-site settings, site host names, how an app's and a site's settings merge.
//! - [`rewrite`]: Rewrite instruction texts, tones and lengths; the user's text as data.
//! - [`rewrite_view`]: what the Rewrite window shows, built from the events of the loop; its place at the selection.
//! - [`screen`]: screen and clipboard context: capture area and masks, recognizer languages, text from recognized
//!   lines, when to capture and the «recognizing» sign, clipboard text without secrets.
//! - [`suggest`]: the suggestion state machine: silence rules, keys, Esc modes, force, placement.
//! - [`personal`]: personalization: secret filter, what is recorded, the profile, default instructions.
//! - [`typo`]: typos in the word being typed: dictionaries, one-edit fixes ordered by frequency and keyboard.
//! - [`emoji`]: the emoji picker after a colon: GitHub short names, filter and order.
//! - [`labs`]: Labs: Word Alternatives and Synonyms settings, filters, the synonyms request and its reply.
//! - [`power`]: Battery Settings: suggestions on request only, a lighter model, shorter completions; power polling.
//! - [`stats`]: Statistics: completed and rewritten words per local day and per app or site.
//! - [`cloud`]: cloud Rewrite through OpenAI, Anthropic or DeepSeek under explicit consent, streamed.
//! - [`firstrun`]: the order of the first run (hardware, libraries, choice, model download, speed probe) and its state.
//! - [`settings`]: the settings file of the application (atomic write, unknown fields kept, damage survived).
//! - [`update`]: update of the portable version: signed manifest, package check, replacement journal, recovery.

pub mod agent;
pub mod apps;
pub mod bundle;
pub mod catalog;
pub mod cloud;
pub mod download;
pub mod emoji;
pub mod emoji_meaning;
pub mod fetch;
pub mod firstrun;
pub mod hardware;
pub mod keys;
pub mod labs;
pub mod power;
pub mod portion;
pub mod personal;
pub mod prompt;
pub mod recommend;
pub mod protocol;
pub mod rewrite;
pub mod rewrite_view;
pub mod rules;
pub mod screen;
pub mod select;
pub mod settings;
pub mod setup;
pub mod spelling;
pub mod stats;
pub mod suggest;
pub mod supervisor;
pub mod text;
pub mod telemetry;
pub mod typo;
pub mod update;
