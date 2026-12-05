//! The main-process loop of WritePilot: it joins the keyboard hook, the field
//! reader, the engine client and the suggestion window around the suggestion logic of `writepilot_core::suggest`.
//!
//! - One thread runs the loop. Hook events and field readings come in over a channel; the engine client is polled
//!   (its event receiver cannot be shared with another thread); timers re-read the field every
//!   [`writepilot_core::keys::RECHECK_MS`] while a suggestion is visible.
//! - Every input goes to [`writepilot_core::suggest::Suggester`], its [`writepilot_core::suggest::Effect`]s are carried
//!   out, and the key snapshot is published to the hook. One clock: [`writepilot_hook::now_ms`].
//! - The outside world sits behind traits ([`KeyHook`], [`FieldSource`], [`Engine`], [`SuggestionView`]), so the loop
//!   is tested on Linux with fakes and a fake clock; the Windows implementations are in [`windows`].
//! - The application (settings window) gets [`RuntimeEvent`]s for the diagnostics screen and the Rewrite
//!   window, changes settings with [`Runtime::apply`], drives Rewrite with [`Runtime::rewrite_action`],
//!   [`Runtime::rewrite_accept`] and [`Runtime::rewrite_cancel`], and reads or deletes saved data and Statistics with
//!   [`Runtime::saved_counts`], [`Runtime::delete_saved`] and [`Runtime::statistics`].
//! - Data sources around the logic: typo dictionaries (loaded in their own thread), the power state
//!   ([`PowerSource`]), the screen and the clipboard ([`ContextSource`], results come back as [`Input`]), the
//!   personalization store ([`DataStore`]).

pub mod cloud;
pub mod acceptance;
pub mod data;
pub mod deadline;
pub mod editor_fonts;
mod orchestrator;
mod hint_memory;
mod rewrite;
pub mod view;
#[cfg(windows)]
pub mod windows;

use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

pub use cloud::{CloudReply, CloudRewriter, CloudThreads};
pub use acceptance::AcceptanceCancelReason;
pub use data::{DataStore, SqlStore, StoreStatus};
pub use orchestrator::{Orchestrator, Services};
pub use writepilot_core::cloud::CloudSettings;
pub use writepilot_core::power::PowerSource;
pub use writepilot_core::rewrite::{
    Action as RewriteAction, Length as RewriteLength, Tone as RewriteTone,
};
pub use writepilot_core::rewrite_view::Refusal as RewriteRefusal;
pub use writepilot_core::screen::{ClipboardFlags, ContextSettings};
pub use writepilot_core::stats::{Count, Day};
pub use writepilot_core::suggest::{HideReason, List, Placement, Rect, Silence};
pub use writepilot_field::{Font, Level, NoTextFieldDetails, Reading, Target, UnreadableReason};
#[cfg(windows)]
pub use writepilot_field::console_identity_helper_from_args;
#[cfg(windows)]
pub use writepilot_replace::preview::helper_from_args as preview_helper_from_args;
#[cfg(windows)]
pub use writepilot_replace::preview::{diagnostics as native_preview_diagnostics, reset_diagnostics as reset_native_preview_diagnostics};
#[cfg(windows)]
pub use writepilot_hook::native_preview_gate_diagnostics;
pub use writepilot_hook::{BarrierState, HookEvent, HookNotice, HookProbeDiagnostics, HookState, InputError};
pub use writepilot_replace::{Capture, Outcome as ReplaceOutcome, Refusal};
pub use overlay::{Button as IconButton, IconClick};
pub use overlay::{Presentation, PresentationKind, PresentationStatus};
pub use overlay::{InputClearance, InputClearanceStatus};
pub type InputClearer = std::sync::Arc<dyn Fn() -> InputClearance + Send + Sync>;
pub type PanelInputClearer = std::sync::Arc<dyn Fn(u64) -> bool + Send + Sync>;

use writepilot_core::keys::{Chord, KeySnapshot};
use writepilot_core::prompt::Context;
use writepilot_core::supervisor::{EngineState, Event};
use writepilot_core::typo::Speller;

/// What the application sets: the suggestion settings, the context sources and the Rewrite defaults.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings {
    pub suggest: writepilot_core::suggest::Settings,
    pub spellcheck_words: writepilot_core::spelling::Words,
    /// Taken over from the next field on, so the cached start of the request does not change while typing.
    pub context: Context,
    /// «Screen Recording» and «Use clipboard for context»: both off by default.
    pub sources: ContextSettings,
    /// None preserves the previous screen-context choice for legacy callers.
    pub positioning: Option<bool>,
    /// Tone and length of «Improve» and of the user's own instruction in the Rewrite window.
    pub rewrite_tone: RewriteTone,
    pub rewrite_length: RewriteLength,
    /// The user's offset from UTC in minutes, for the local day of Statistics.
    pub utc_offset_min: i32,
    /// Cloud Rewrite: used only when `cloud::admit` lets it, otherwise Rewrite is local.
    pub cloud: CloudSettings,
    /// Where the user dragged the suggestion strip (`writepilot_core::settings::Settings::strip_at`); `None`, at
    /// the caret.
    pub strip_at: Option<(i32, i32)>,
}

/// The keyboard hook as the loop uses it (`writepilot_hook::Hook` on Windows).
pub trait KeyHook {
    fn set_preview_clearer(&mut self, _clearer: Option<InputClearer>) {}
    /// Blank native lines reserve room for the separately rendered grey overlay.
    fn reservation_supported(&self, _reading: &Reading) -> bool { false }
    fn needs_reservation_clearance(&self, _reading: &Reading, _additional_lines: u8) -> bool { false }
    fn reserve_preview(&mut self, _reading: &Reading, _additional_lines: u8, _clearance: Option<InputClearance>) -> PreviewPreparation { PreviewPreparation::Unavailable }
    /// A host operation completed; obtain a fresh reading before revealing the overlay.
    fn poll_preview(&mut self) -> bool { false }
    /// Closed technical state only: never source text, target identifiers or geometry.
    fn preview_status(&self) -> Option<NativePreviewStatus> { None }
    fn preview_blocks_presentation(&self, _reading: &Reading) -> bool { false }
    /// Optional native RichEdit draft. Receipt is completed only after exact native
    /// text/style readback; unsupported fields keep the ordinary overlay path.
    fn show_preview(&mut self, _reading: &Reading, _text: &str) -> Option<Presentation> { None }
    fn clear_preview(&mut self) {}
    /// A changing/finished candidate can leave an owned source-word height lease.
    fn hide_preview(&mut self, _reason:HideReason) {self.clear_preview();}
    fn clear_preview_for_context(&mut self) -> bool { self.clear_preview(); true }
    fn stop_preview(&mut self) { self.clear_preview(); }
    /// False withholds an ambiguous reading before it can reach model/history/store.
    fn project_preview(&mut self, _reading: &mut Reading) -> bool { true }
    /// Enqueue on one worker; UIA, clipboard and readback must never run on the runtime thread.
    fn start_accept(&mut self, request: acceptance::AcceptRequest);
    fn poll_accept(&mut self) -> Vec<acceptance::AcceptResult>;
    /// Ask the hook thread to transfer this lease to an eligible FIFO head.
    fn continue_accept(&mut self, target: writepilot_hook::Target, lease: acceptance::AcceptLease,
        candidate: KeySnapshot, cancel: acceptance::AcceptCancellation) -> bool;
    /// Commit key-pair bookkeeping when a transferred press starts insertion.
    fn start_continuation(&mut self, lease: acceptance::AcceptLease);
    /// Nonblocking, generation scoped release. An unstarted transfer returns to the FIFO first.
    fn finish_accept(&mut self, lease: acceptance::AcceptLease, replay: bool);
    /// Finish a deferred Rewrite after a fresh match of the original editor.
    fn finish_rewrite_shortcut(&mut self, target: &Target, lease: acceptance::AcceptLease, replay: bool);
    fn accept_lease_valid(&self, lease: acceptance::AcceptLease) -> bool;
    /// Serialize a successful Rewrite opening with the hook's shortcut return/expiry decision.
    fn claim_rewrite_shortcut(&mut self, target: &Target, lease: acceptance::AcceptLease) -> bool;
    fn publish(&mut self, snapshot: KeySnapshot);
    /// The window of the open Rewrite session: while set, `Enter` and `Esc` there are the Rewrite
    /// window's whatever the snapshot, `Tab` and the digits until a key goes to that window; `None` when the session ends or its instruction field has the focus.
    /// `WinHook` passes it to the hook thread; a hook without this keeps the snapshot rule alone.
    fn set_rewrite_source(&mut self, _source: Option<writepilot_core::keys::RewriteSource>) {}
    /// Queue candidates together with their exact receipt gates before allowing rendering.
    fn publish_presented(&mut self, snapshot: KeySnapshot, checks: writepilot_hook::PresentationChecks);
    /// Type `text` into the field `target`, refused if the focus is no longer there.
    fn insert_text(&mut self, text: &str, target: &Target) -> Result<(), InputError>;
    /// Legacy synchronous input backend. Completion acceptance uses `start_accept` and its
    /// typed mutation result; errors here must not be treated as permission for a fallback.
    fn paste_text(&mut self, text: &str, target: &Target) -> Result<(), Refusal>;
    /// Give a swallowed key back to the application.
    fn send_chord(&mut self, chord: Chord, target: &Target) -> Result<(), InputError>;
    /// Rewrite: the selection of the field `target`, or the sentence or line at its caret (`writepilot_replace::capture`).
    fn rewrite_capture(&mut self, target: &Target) -> Result<Capture, Refusal>;
    /// Release an automatic Rewrite selection if the original editor still reports it unchanged.
    fn rewrite_restore_caret(&mut self, capture: &Capture);
    /// Rewrite: `text` in place of the captured range once the field is checked unchanged, then confirmed
    /// (`writepilot_replace::replace`).
    fn rewrite_replace(&mut self, capture: &Capture, text: &str) -> ReplaceOutcome;
    /// «Improve Compatibility With This App»: the programs (`.exe` names) whose input may take the
    /// fallback ways; the whole list each time the settings change.
    fn set_compatibility(&mut self, apps: Vec<String>);
    /// Hold the user's keys for at most `ms` while the double-space period goes in, so a key pressed meanwhile lands
    /// after «. » and not before it: `writepilot_hook`'s
    /// `delay_user_keyboard_for`.
    fn hold_keys(&mut self, _ms: u64) {}
    /// The held keys go to the application in their order.
    fn release_keys(&mut self) {}
    /// Release the hook-thread owner started when an AcceptWord/AcceptAll key was swallowed.
    fn release_accept_hold(&mut self) {}
    /// Quiet mode: the focus has no field to write in, or a program holds the screen in exclusive
    /// full screen, and nothing of WritePilot is shown or waiting. The hook then keeps only what the keys need and
    /// drops the always-on mouse capture, so a game or any window without a field is not slowed down; `false`
    /// returns to the ordinary work. Sent only when the value changes.
    fn set_quiet(&mut self, _quiet: bool) {}
}

/// A field as the context sources name it: app, site, element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldKey {
    pub app: String,
    pub domain: Option<String>,
    pub element: u64,
}

/// The screen and the clipboard (`crates/screen` on Windows). Neither call blocks the loop: results come back as
/// [`Input::Screen`] and [`Input::Clipboard`].
pub trait ContextSource {
    /// Capture and recognize the screen around `field` (physical pixels) in the window of `target`; `language` is the
    /// language tag of the app or site rule, tried first by the recognizer.
    fn capture_screen(&mut self, ticket: u64, target: &Target, field: Rect, language: Option<&str>);
    /// Read the clipboard for the field `field`.
    fn read_clipboard(&mut self, field: FieldKey);
}

/// The field reader (`writepilot_field::FieldReader` on Windows); readings come back as [`Input::Reading`].
pub trait FieldSource {
    fn read_now(&mut self);
    /// A key went to the application: read when the field has taken it.
    fn read_after_key(&mut self);
    /// «Improve Compatibility With This App»: the programs (`.exe` names) whose fields may be read
    /// the fallback ways; the whole list each time the settings change.
    fn set_compatibility(&mut self, apps: Vec<String>);
    /// Quiet mode (see [`KeyHook::set_quiet`]): no field in the focus or exclusive full screen, nothing
    /// shown or waiting. The reader may then spare the synchronous UI Automation work in the focused window;
    /// focus changes are still read. `false` returns to the ordinary reading. Sent only when the value changes.
    fn set_quiet(&mut self, _quiet: bool) {}
}

/// Whether a program holds the screen in exclusive full-screen Direct3D: no field can be there, so the
/// loop goes quiet while it does. Polled from the loop thread at most once a second.
pub trait FullscreenSource {
    fn exclusive_fullscreen(&mut self) -> bool;
}

/// The engine client (`writepilot_engine::client::Client` on Windows).
pub trait Engine {
    /// A suggestion request; returns the engine's request number.
    fn suggest(&mut self, stable: &str, typed: &str, max_words: u32) -> u64;
    /// Next-word alternatives at the end of `typed` after the field's `stable` start, which the engine never cuts
    /// (Word Alternatives); returns the request number.
    fn alts(&mut self, stable: &str, typed: &str, count: u32) -> u64;
    /// Scores of a typo's candidates `words` (the typed word first) right after `typed`; returns the
    /// request number.
    fn score(&mut self, stable: &str, typed: &str, words: &[String]) -> u64;
    /// A Rewrite-style request to the local model (Synonyms); returns the request number.
    fn rewrite(&mut self, instruction: &str, text: &str, max_tokens: u32) -> u64;
    fn cancel(&mut self, id: u64);
    /// Events that came since the last call, in order.
    fn poll(&mut self) -> Vec<Event>;
}

/// Diagnostic stages for the lifetime of a completion. Tickets are the core's offer lineage.
#[derive(Clone, Copy, Debug)]
pub enum HintTrace {
    Read { source_changed: bool, context_changed: bool, after_input: bool, silence: Option<Silence>, held: bool },
    Request,
    Cancel,
    FocusLeft,
    Hidden(HideReason),
    Reply { shows: bool, ended: bool },
    Park { entry: u64 },
    Restore { entry: u64 },
    Submitted { generation: Option<u64> },
    Skipped(&'static str),
}

/// What the suggestion window draws: the text, where (in the line or in the mirror window) and the field's
/// geometry in physical screen pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct SuggestionFrame {
    pub text: String,
    pub placement: Placement,
    pub caret: Option<Rect>,
    pub field: Option<Rect>,
    /// DPI of the monitor with the caret (96 when the field does not say).
    pub dpi: u32,
    /// The field's font when both its name and size are known.
    pub font: Option<Font>,
    /// The caret's visual line, the text before the caret on it with its rectangle, and the line step, when the field
    /// gives them: the window fits the font size, the baseline and a wrapped hint's edges to them.
    pub line: Option<Rect>,
    pub line_before: Option<(Rect, String)>,
    pub line_step: Option<i32>,
    /// The field the frame was read from, for the geometry log; no text of the field.
    pub origin: FrameOrigin,
    /// The field named no font and `font` is the default family guessed for it, without a size.
    pub font_guessed: bool,
    /// Fit the line's baseline to the screen's pixels: only while the screen context is on.
    pub pixel_fit: Option<overlay::PixelFit>,
    /// Blank lines between the caret's line and the next line of the field's own text, `None` when none follows: a
    /// wrapped hint stops above that text.
    pub free_lines_below: Option<u32>,
}

/// Program, element class, element number and reading level of a frame's field.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FrameOrigin {
    pub app: String,
    pub class_name: String,
    pub element: u64,
    /// Foreground HWND, focused HWND and PID for RAM-only font calibration identity.
    pub window: (isize, isize, u32),
    pub level: String,
}

/// Hidden layout and native space preparation never acknowledge visible pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PreviewPreparation {
    Pending,
    Ready { additional_lines: u8 },
    #[default]
    Unavailable,
}

/// The suggestion window (`crates/overlay`): drawing only, it reads nothing from foreign fields.
pub trait SuggestionView {
    /// Local diagnostic observation. Never changes the reading, request or presentation.
    fn hint_trace(&mut self, _reading: &Reading, _stage: HintTrace, _ticket: Option<u64>) {}

    /// Only a matching acknowledged inline/wrapped hint may keep its pixels
    /// while a passed key is still absent from the field reader. A panel (or
    /// an unacknowledged render) can cover the native character being typed.
    fn hint_is_inline(&self) -> bool { false }
    /// Retire pending paints before input, retaining only already committed inline pixels.
    fn prepare_hint_input(&mut self) -> bool { self.hint_is_inline() }
    fn input_clearer(&self) -> Option<InputClearer> { None }
    fn panel_input_clearer(&self) -> Option<PanelInputClearer> { None }
    /// Stop drawing old hint pixels before the acceptance worker may mutate its host.
    fn clear_for_input(&mut self) -> Option<overlay::InputClearance> { self.hide_at_once(); None }
    fn prepare_wrap(&mut self, _frame: &SuggestionFrame) -> PreviewPreparation { PreviewPreparation::Unavailable }
    fn poll_wrap(&mut self) -> bool { false }
    /// Observation only: the native host owns drawing and this exact receipt.
    fn native_preview(&mut self, _frame: &SuggestionFrame, _receipt: &Presentation) {}
    /// Consume render acknowledgements/diagnostics without waiting for rendering.
    fn poll(&mut self) {}
    /// The exact last enqueued presentation of this kind. Implementations must explicitly
    /// acknowledge rendering; a requested frame or an unrelated icon frame is not visible.
    fn presentation(&self, kind: PresentationKind) -> Option<Presentation>;
    /// Width of `text` in pixels in the field's font; `None` if it cannot be measured (then the mirror window).
    fn text_width(&mut self, text: &str, font: &Font, dpi: u32) -> Option<i32>;
    /// Whether [`SuggestionView::show`] and [`SuggestionView::show_fix`] would put `frame` on screen: there is a place
    /// to draw it (the field's rectangle or the caret's, [`view::to_request`]). The loop asks before showing and
    /// offers the keys only what is drawn. A window with other limits overrides it.
    fn can_show(&self, frame: &SuggestionFrame) -> bool {
        view::to_request(frame).is_some()
    }
    /// Show `frame`, replacing what is shown.
    fn show(&mut self, frame: &SuggestionFrame);
    /// Show `frame` as the continuation of the hint frame shown last, with nothing hidden in between: the same field
    /// and place, the old text a byte prefix of the new. The old receipt is superseded instead of revoked, so the text
    /// its lineage has shown and acknowledged stays acceptable while this one is drawn. A view without lineages must
    /// call its own [`SuggestionView::show`] here explicitly; a wrapper view must forward to its inner view. There is no
    /// default, so a view that forgets the forwarding does not compile instead of silently revoking every receipt.
    fn show_continuation(&mut self, frame: &SuggestionFrame);
    fn hide(&mut self);
    /// Hide the suggestion or the fix without the fade-out: the field's window began to move, and
    /// the hint must not stay on the old place of the screen while the window goes.
    fn hide_at_once(&mut self) {
        self.hide();
        self.hide_fix();
    }
    /// Show the fix of the word being typed the way a suggestion is shown: `frame.text` is the fix,
    /// `typed` the text before the caret it replaces on `Tab`.
    fn show_fix(&mut self, frame: &SuggestionFrame, typed: &str);
    fn hide_fix(&mut self);
    /// Show a list (emoji, Word Alternatives, Synonyms) near the caret or the selection, replacing a shown list.
    fn show_list(&mut self, frame: &ListFrame);
    fn hide_list(&mut self);
    /// The WritePilot icon next to the active field: `field` in physical screen pixels, `target` the field
    /// whose window is asked which place next to it is free.
    fn show_icon(&mut self, field: Rect, dpi: u32, target: &Target);
    fn hide_icon(&mut self);
    /// Clicks on the icon since the last call, in order.
    fn icon_clicks(&mut self) -> Vec<IconClick>;
    /// Rows of the suggestion strip clicked since the last call, in order, each with the ticket of the strip it
    /// went down on (`List::ticket`).
    fn list_clicks(&mut self) -> Vec<(u64, usize)>;
    /// Where the user dropped the dragged suggestion strip since the last call (its panel's top-left corner).
    fn strip_moves(&mut self) -> Vec<(i32, i32)> {
        Vec::new()
    }
    /// Alt is held down now: an Alt-click on the icon types its plain `Tab` once Alt is up, so the
    /// application does not get Alt+Tab.
    fn alt_held(&self) -> bool;
    /// Keep every window of the view out of screenshots and screen recordings, or let them in.
    fn hide_from_capture(&mut self, hidden: bool);
}

/// What the list window draws: the list and the field's geometry in physical screen pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct ListFrame {
    pub list: List,
    pub caret: Option<Rect>,
    pub field: Option<Rect>,
    /// DPI of the monitor with the caret (96 when the field does not say).
    pub dpi: u32,
    /// Where the user dragged the suggestion strip (`Settings::strip_at`).
    pub strip_at: Option<(i32, i32)>,
}

/// The engine as the diagnostics screen shows it.
#[derive(Debug, Clone, PartialEq)]
pub enum EngineStatus {
    /// No engine: no model installed or the client did not start; the reason is for the user.
    Unavailable(String),
    State(EngineState),
}

/// The focused field as the diagnostics screen shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldStatus {
    pub app: String,
    pub domain: Option<String>,
    pub level: Level,
    pub caret_known: bool,
}

/// What failed to reach the application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputAction {
    /// Accepted suggestion text.
    Insert,
    /// A swallowed key given back.
    SendKey,
    /// A typo fix, an emoji or a synonym put in place of text in the field.
    Replace,
}

/// Native preview stages for diagnosing a hidden or refused frame without user data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativePreviewStatus {
    pub reservation_phase: u8,
    pub lines: u8,
    pub fresh_read: bool,
    pub active: bool,
    pub clearing: bool,
    pub helper_ready: bool,
    pub parent_phase: &'static str,
    pub show_gate: &'static str,
    pub source_refusal: u8,
    pub hresult: i32,
    pub projection_bits: u32,
}

/// Events for the application.
#[derive(Debug, Clone, PartialEq)]
pub enum RuntimeEvent {
    Engine(EngineStatus),
    Hook(HookState),
    /// One input batch the hook did not deliver; the hook stays installed, so this never changes [`RuntimeEvent::Hook`].
    HookNotice(HookNotice),
    /// The Rewrite key went to the application instead of opening Rewrite, and why (a closed code, no text): decided by
    /// the hook from the snapshot, or by the runtime when the recheck after a possible line break failed.
    /// With [`RewritePass::Unreadable`](writepilot_core::keys::RewritePass::Unreadable) the second field is the
    /// reader's closed code of the latest unreadable reading the logic took (`None`: that reading recorded none, or
    /// there was none); for every other reason it is `None`. The third field is what the reader saw of
    /// the element when that code is [`UnreadableReason::NoTextField`] (control type, patterns, whether it is the
    /// current focus), otherwise `None`; for the local log only.
    RewriteKeyPassed(writepilot_core::keys::RewritePass, Option<UnreadableReason>, Option<NoTextFieldDetails>),
    /// A transition of the input barrier around our own draft: input to the draft's field is held while its cleanup is
    /// unconfirmed. Sent once per transition by the hook thread; never changes [`RuntimeEvent::Hook`].
    InputBarrier(BarrierState),
    NativePreview(NativePreviewStatus),
    /// Why the focused field has no suggestion (`None`: suggestions are on).
    Silence(Option<Silence>),
    /// The field, its reading method or whether its caret is known changed.
    Field(FieldStatus),
    /// A suggestion appeared: clock reading and time from the request.
    SuggestionShown {
        at_ms: u64,
        latency_ms: u64,
    },
    /// Numeric RAM entry identity only; never the source or hint text.
    SuggestionMemory { entry: u64, restored: bool },
    /// A visible suggestion was hidden after `shown_ms` on screen.
    SuggestionHidden {
        shown_ms: u64,
        reason: HideReason,
    },
    /// The visible suggestion gave its place to another text (not its own letters typed or erased) after `shown_ms`
    /// on screen, with no key of the user since it appeared: the field's flicker, not typing.
    SuggestionReplaced {
        shown_ms: u64,
    },
    /// A reading told the typed text after the unmoved caret and was held back once.
    ReadingHeld,
    /// An asynchronous insertion was submitted; no text or target identity is included.
    AcceptanceStarted {
        id: u64,
        at_ms: u64,
        deadline_ms: u64,
    },
    /// Runtime abandoned that insertion. Replay is a request: the hook still checks its
    /// exact lease, target and mutation state before returning the accepting key.
    AcceptanceCancelled {
        id: u64,
        at_ms: u64,
        reason: AcceptanceCancelReason,
        replay_requested: bool,
    },
    /// Input was refused (the target changed, the hook is down): the suggestion was dropped. When accepted text did
    /// not go into a field that is still the same, the key that asked for it is sent to the application after this
    /// event.
    InputFailed {
        action: InputAction,
        error: InputError,
    },
    /// The app gives its text only with accessibility on and turning it on did not work: show how to.
    AccessibilitySetup {
        app: String,
        setup_needed: bool,
        accessibility_off: bool,
    },
    /// The focused field no longer needs accessibility turned on (it gives its text, or another field has the focus):
    /// the advice of [`RuntimeEvent::AccessibilitySetup`] no longer applies.
    AccessibilitySetupGone,
    /// A click on the field icon: the application opens the settings of this app or site.
    IconClicked {
        app: String,
        domain: Option<String>,
    },
    /// The user dragged the suggestion strip to here (its panel's top-left corner, physical screen pixels): the
    /// application saves it (`Settings::strip_at`); the loop already shows the strip there.
    StripMoved { at: (i32, i32) },
    /// Screen recognition started or ended: the tray icon shows it.
    Recognizing(bool),
    /// The screen could not be recognized (no recognizer language installed, the capture failed): the request goes
    /// without screen text; the reason is for the diagnostics screen.
    ScreenUnavailable {
        reason: String,
    },
    /// The machine went on battery or back to mains. With «Switch to a lighter model» the application
    /// restarts the engine with `power::lighter_model` (a new [`Runtime`]).
    Battery {
        on_battery: bool,
    },
    /// The personalization store at start and after a change.
    Store(StoreStatus),
    /// `Ctrl+D`: the text to rewrite was captured; the Rewrite window opens at the selection and shows
    /// it; a variant is asked for only when the user chooses an action there.
    RewriteStarted {
        session_id: u64,
        text: String,
        word_selected: bool,
        spelling_language: writepilot_core::spelling::Language,
        caret: Option<Rect>,
        field: Option<Rect>,
        dpi: u32,
    },
    /// The next piece of the variant.
    RewriteToken {
        text: String,
    },
    /// Another action or instruction was chosen, or the profile was deleted: the variant so far is dropped and a new
    /// one follows.
    RewriteRestarted { session_id: u64, revision: u64 },
    /// The variant is complete.
    RewriteDone {
        text: String,
    },
    /// No variant: nothing to rewrite, the instruction does not fit, the engine failed or there is none. The source
    /// text is untouched.
    RewriteFailed {
        reason: String,
    },
    /// The variant replaced the text in the application, confirmed; the window closes.
    RewriteReplaced {
        text: String,
    },
    /// The text was not replaced (the field changed, focus left, the field gives no safe replacement): the variant
    /// stays in the window for copying, with the reason; `partial` is what reached the field when typing stopped
    /// half-way.
    RewriteRefused {
        reason: String,
        /// What the Rewrite window names (`reason` is the technical text).
        kind: RewriteRefusal,
        variant: String,
        partial: Option<String>,
    },
    /// The Rewrite was closed without replacing (`Esc` through the hook, [`Runtime::rewrite_cancel`], or the focus
    /// went to another field or application): the window hides, the source text is untouched
    ///.
    RewriteCancelled,
    /// A key the hook caught for the open Rewrite window itself: `Tab`, `Shift+Tab`, `Esc` (the window
    /// goes back from its options or closes), `Enter` (only to end a waiting step), or a digit with its action.
    RewriteKey(writepilot_core::rewrite_view::WindowKey),
    /// The loop no longer holds the session `session_id` (a newer `Ctrl+D` replaced it without starting, the loop
    /// stopped, or the window asked to close a session the loop does not know): its window closes, if still open
    /// with that session.
    RewriteClosed { session_id: u64 },
    /// The field holds `text` WritePilot typed for an accepted suggestion or a Word Alternative: what Statistics counts
    /// ([`writepilot_core::stats::completed_words`]), with the field's app and site.
    Completed {
        at_ms: u64,
        exe: String,
        domain: Option<String>,
        text: String,
    },
}

/// What the hook and the field reader feed into the loop.
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    Hook(HookEvent),
    /// `at_ms` on the clock of [`writepilot_hook::now_ms`].
    Reading(Box<Reading>),
    /// The source focus changed before a new field could be read; `seq` shares the reader's ordering.
    FocusChanged { seq: u64 },
    /// The field's window began to move or to be minimized (`writepilot_field::FieldEvent::WindowMoving`).
    WindowMoving,
    /// Its move ended (`writepilot_field::FieldEvent::WindowMoveEnded`).
    WindowMoveEnded,
    /// The recognized screen text of capture `ticket` ([`ContextSource::capture_screen`]).
    Screen {
        ticket: u64,
        text: String,
    },
    /// A reply of cloud Rewrite request `id` ([`CloudRewriter::start`]).
    Cloud {
        id: u64,
        reply: CloudReply,
    },
    /// The clipboard as read for `field`, with the marks password managers put on it.
    Clipboard {
        field: FieldKey,
        text: String,
        flags: ClipboardFlags,
    },
}

/// What «Delete…» removes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Deletion {
    /// «Delete All…».
    All,
    /// The texts of one app or site: the key [`Runtime::saved_counts`] gives.
    Scope(String),
}

/// Statistics of a period.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Statistics {
    /// Days with at least one word, in date order.
    pub by_day: Vec<(Day, Count)>,
    /// Apps and sites with at least one word, by key.
    pub by_place: Vec<(String, Count)>,
    pub total: Count,
}

type Reply<T> = Sender<Result<T, String>>;

/// An exact window operation, revoked immediately when a newer action or Cancel
/// reaches the native window, even if its runtime message is still queued.
#[derive(Clone, Debug)]
pub struct RewriteOwnership {
    pub session_id: u64,
    pub revision: u64,
    pub active: Arc<std::sync::atomic::AtomicBool>,
}

/// One ordering source shared by native window commands and internal restarts.
pub fn next_rewrite_revision() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

enum Msg {
    Input(Input),
    Apply(Box<Settings>),
    Speller(Arc<Speller>),
    RewriteAction(RewriteAction),
    RewriteActionWithSkills { action: RewriteAction, skills: Box<writepilot_core::rewrite::Skills>, auto_apply: bool, ownership: Option<RewriteOwnership> },
    RewriteAccept,
    RewriteAcceptFor { session: u64, revision: u64 },
    RewriteCancel,
    RewriteCancelFor { session: u64 },
    RewriteFocusFor { session: u64, focused: bool },
    Counts(Reply<Vec<(String, u64)>>),
    Delete(Deletion, Reply<()>),
    Stats(Day, Day, Reply<Statistics>),
    Stop,
}

/// Sends hook events and readings into the loop.
#[derive(Clone)]
pub struct Feed(Sender<Msg>);

impl Feed {
    /// False once the loop has ended.
    pub fn send(&self, input: Input) -> bool {
        self.0.send(Msg::Input(input)).is_ok()
    }
}

/// Poll interval while waiting for the engine or completing an acceptance lease.
pub const BUSY_POLL_MS: u64 = 4;
/// Wake-up otherwise: engine state changes and the timers of the logic (Esc pause, temporary toggle).
pub const IDLE_POLL_MS: u64 = 100;

/// The running loop. Dropping it stops the loop and the backends.
pub struct Runtime {
    tx: Sender<Msg>,
    thread: Option<JoinHandle<()>>,
}

impl Runtime {
    /// New settings: the visible suggestion is dropped and requested again under them.
    pub fn apply(&self, settings: Settings) {
        let _ = self.tx.send(Msg::Apply(Box::new(settings)));
    }

    /// Rewrite window: a quick action or the user's own instruction; a new variant replaces the one shown.
    pub fn rewrite_action(&self, action: RewriteAction) {
        let _ = self.tx.send(Msg::RewriteAction(action));
    }

    /// A window action with the current file's skills. Edit with AI arms replacement
    /// only for this request; cancellation or a newer action drops the old request.
    pub fn rewrite_action_with_skills(&self, action: RewriteAction, skills: writepilot_core::rewrite::Skills, auto_apply: bool, ownership: Option<RewriteOwnership>) {
        let _ = self.tx.send(Msg::RewriteActionWithSkills { action, skills: Box::new(skills), auto_apply, ownership });
    }

    /// Rewrite window, `Enter`: the variant replaces the source text, once complete if it is still coming.
    pub fn rewrite_accept_for(&self, session: u64, revision: u64) {
        let _ = self.tx.send(Msg::RewriteAcceptFor { session, revision });
    }
    pub fn rewrite_cancel_for(&self, session: u64) {
        let _ = self.tx.send(Msg::RewriteCancelFor { session });
    }

    pub fn rewrite_accept(&self) {
        let _ = self.tx.send(Msg::RewriteAccept);
    }

    /// Rewrite window, `Esc`: the window closes, the source text stays as it is.
    pub fn rewrite_cancel(&self) {
        let _ = self.tx.send(Msg::RewriteCancel);
    }

    /// The Rewrite window's instruction field took the focus (`true`) or gave it back to the application: while it has
    /// it, `Enter`, `Tab` and `Esc` are the window's, not taken by the keyboard hook.
    pub fn rewrite_window_focus_for(&self, session: u64, focused: bool) {
        let _ = self.tx.send(Msg::RewriteFocusFor { session, focused });
    }

    fn ask<T>(&self, make: impl FnOnce(Reply<T>) -> Msg) -> Result<T, String> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(make(tx))
            .map_err(|_| "the runtime has stopped".to_string())?;
        rx.recv()
            .map_err(|_| "the runtime has stopped".to_string())?
    }

    /// Saved texts per app or site.
    pub fn saved_counts(&self) -> Result<Vec<(String, u64)>, String> {
        self.ask(Msg::Counts)
    }

    /// «Delete All…» or the texts of one app or site; the profile built from them goes at once, also in the field
    /// the caret is in.
    pub fn delete_saved(&self, what: Deletion) -> Result<(), String> {
        self.ask(|tx| Msg::Delete(what, tx))
    }

    /// Completed and rewritten words of the days `from..=to`.
    pub fn statistics(&self, from: Day, to: Day) -> Result<Statistics, String> {
        self.ask(|tx| Msg::Stats(from, to, tx))
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Starts the loop thread with the backends `make` builds in it (it gets the [`Feed`] for hook events and readings)
/// and the clock `now`.
pub fn spawn<H, F, E, V, M, C>(
    settings: Settings,
    events: Sender<RuntimeEvent>,
    make: M,
    now: C,
) -> Runtime
where
    H: KeyHook + 'static,
    F: FieldSource + 'static,
    E: Engine + 'static,
    V: SuggestionView + 'static,
    M: FnOnce(Feed) -> (H, F, E, V, Services) + Send + 'static,
    C: Fn() -> u64 + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let feed = Feed(tx.clone());
    let speller_tx = tx.clone();
    // the dictionaries take a fraction of a second to load: typos are checked from the first reading after that
    std::thread::Builder::new()
        .name("writepilot-runtime-speller".into())
        .spawn(move || {
            let _ = speller_tx.send(Msg::Speller(Arc::new(Speller::builtin())));
        })
        .expect("speller thread");
    // the filter of secrets compiles its rules on first use (a fraction of a second): before the loop needs it for the
    // clipboard and the screen text; a loop that gets there first waits for this compilation, not for its own
    std::thread::Builder::new()
        .name("writepilot-runtime-secrets".into())
        .spawn(writepilot_core::personal::secrets::prepare)
        .expect("secrets thread");
    let thread = std::thread::Builder::new()
        .name("writepilot-runtime".into())
        .spawn(move || {
            let (hook, field, engine, view, services) = make(feed);
            let mut o = Orchestrator::new(settings, hook, field, engine, view, services, events);
            o.start();
            loop {
                let t = now();
                let poll = o.poll_interval_ms(t);
                let wait = o
                    .next_wake()
                    .map_or(poll, |at| at.saturating_sub(t).min(poll));
                match rx.recv_timeout(Duration::from_millis(wait)) {
                    Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => {
                        o.stop();
                        break;
                    }
                    Ok(Msg::Input(Input::Hook(e))) => o.on_hook(e, now()),
                    Ok(Msg::Input(Input::Reading(r))) => o.on_reading(*r, now()),
                    Ok(Msg::Input(Input::FocusChanged { seq })) => o.on_focus_changed(seq, now()),
                    Ok(Msg::Input(Input::WindowMoving)) => o.on_window_moving(now()),
                    Ok(Msg::Input(Input::WindowMoveEnded)) => o.on_window_moved(now()),
                    Ok(Msg::Input(Input::Screen { ticket, text })) => {
                        o.on_screen(ticket, text, now())
                    }
                    Ok(Msg::Input(Input::Clipboard { field, text, flags })) => {
                        o.on_clipboard(field, &text, flags, now())
                    }
                    Ok(Msg::Apply(s)) => o.apply(*s, now()),
                    Ok(Msg::Speller(s)) => o.set_speller(s),
                    Ok(Msg::RewriteAction(a)) => o.rewrite_action(a, now()),
                    Ok(Msg::RewriteActionWithSkills { action, skills, auto_apply, ownership }) => o.rewrite_action_with_skills(action, *skills, auto_apply, ownership, now()),
                    Ok(Msg::RewriteAccept) => o.rewrite_accept(now()),
                    Ok(Msg::RewriteAcceptFor { session, revision }) => o.rewrite_accept_for(session, revision, now()),
                    Ok(Msg::RewriteCancel) => o.rewrite_cancel(now()),
                    Ok(Msg::RewriteCancelFor { session }) => o.rewrite_cancel_for(session, now()),
                    Ok(Msg::RewriteFocusFor { session, focused }) => o.rewrite_window_focus_for(session, focused),
                    Ok(Msg::Input(Input::Cloud { id, reply })) => o.on_cloud(id, reply, now()),
                    Ok(Msg::Counts(reply)) => {
                        let _ = reply.send(o.saved_counts());
                    }
                    Ok(Msg::Delete(what, reply)) => {
                        let _ = reply.send(o.delete_saved(what, now()));
                    }
                    Ok(Msg::Stats(from, to, reply)) => {
                        let _ = reply.send(o.statistics(from, to));
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                }
                o.pump_engine(now());
                o.pump_icon(now());
                o.pump_list(now());
                o.on_timer(now());
            }
        })
        .expect("runtime thread");
    Runtime {
        tx,
        thread: Some(thread),
    }
}

#[cfg(windows)]
pub use windows::start;

#[cfg(any(windows,test))]
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
enum CaptureRecovery {Wait,Reuse,Start}
#[cfg(any(windows,test))]
fn capture_recovery(existing_capture:bool,retiring:bool)->CaptureRecovery {
    if retiring{CaptureRecovery::Wait}else if existing_capture{CaptureRecovery::Reuse}else{CaptureRecovery::Start}
}
#[cfg(test)]
mod capture_recovery_tests {
    #[test]
    fn restored_existing_capture_is_rebound_without_attempting_a_duplicate_instance(){
        // Inject the watchdog restoring the original instance. An attempted new
        // instance would be refused while this owner remains ACTIVE.
        let mut original_owned=false;let mut starts=0;let mut admitted=false;
        for restored in [false,true] {
            original_owned|=restored;
            match super::capture_recovery(original_owned,false){
                super::CaptureRecovery::Reuse=>admitted=true,
                super::CaptureRecovery::Start=>{starts+=1;admitted=false;},
                super::CaptureRecovery::Wait=>{},
            }
        }
        assert!(admitted,"a restored keyboard+mouse owner must resume readings");
        assert_eq!(starts,1,"no duplicate Hook::start after the original owner recovered");
        assert_eq!(super::capture_recovery(true,true),super::CaptureRecovery::Wait);
    }
}
