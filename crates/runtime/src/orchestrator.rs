//! The loop's state without threads: every call takes the clock reading, so the tests drive it with a fake clock.
use crate::{Presentation, PresentationKind, PresentationStatus};

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::mpsc::Sender;

use writepilot_core::cloud::{self, CloudSettings};
use writepilot_core::keys::{Chord, Command, KeySnapshot, NO_MODS, RECHECK_MS, RewritePass, SCAN_TAB, STALE_MS};
use writepilot_core::rules::RuleKey;
use writepilot_core::personal::{self, profile::Writing, record::Recorder, record::Sample};
use writepilot_core::power::PowerWatch;
use writepilot_core::protocol::Outcome;
use writepilot_core::rewrite::reply::Reply as RewriteReply;
use writepilot_core::rewrite::{Action, Length, RewriteContext, Tone};
use writepilot_core::rewrite_view::Refusal as RewriteRefusal;
use writepilot_core::rules::language_name;
use writepilot_core::screen::{
    Capture as ScreenCapture, ClipboardFlags, ContextSettings, ScreenContext, clipboard_context,
};
use writepilot_core::stats::{self, Count, Day, MemoryStats, StatsStore};
use writepilot_core::suggest::{
    self, Effect, Field, Geometry, HideReason, List, Reply, Silence, Suggester,
};
use writepilot_core::supervisor::Event;
use writepilot_core::typo::Speller;
use writepilot_field::{Reading, Target};
use writepilot_hook::{HookEvent, HookState, InputError};
use writepilot_replace::{Capture, Confirmation, Outcome as ReplaceOutcome, Refusal};

use crate::acceptance::{AcceptRequest, AcceptLease, AcceptCancellation, AcceptanceCancelReason, MutationRisk, PendingAcceptance};
use crate::cloud::{CloudReply, CloudRewriter};
use crate::rewrite::{Running, Session};
use crate::view;
use crate::{
    ContextSource, DataStore, Deletion, Engine, EngineStatus, FieldKey, FieldSource, FieldStatus,
    FullscreenSource, IconButton, InputAction, KeyHook, ListFrame, PowerSource, Rect, RuntimeEvent, Settings,
    Statistics, StoreStatus, SuggestionFrame, SuggestionView,
};

/// How long a `Ctrl+D` capture waits for the field to show a key that went to the application just before it.
const REWRITE_SETTLE_MS: u64 = 300;
/// How long a suggestion that no longer fits the typed text waits for the next one to replace it in place:
/// above the engine's usual time to a first word on a fast machine (24–96 ms in one log, 22–68 ms on a slower
/// processor).
pub const FADE_MS: u64 = 150;
/// Release the display hold after this long (0.3 s).
/// Drawing still requires a reading of the caret after the confirmed native edit.
pub const ACCEPT_DISPLAY_FALLBACK_MS: u64 = 300;
/// A quick second `Space` waits at most this long for a reading that shows the first one.
const SPACE_SETTLE_MS: u64 = 150;
/// How long the user's keys are held at most while the period of a quick second `Space` goes in: the wait for a
/// reading and the input itself.
const SPACE_HOLD_MS: u64 = SPACE_SETTLE_MS + 250;
/// The window process that draws the Rewrite window: its windows are WritePilot's own too.
const UI_EXE: &str = "WritePilot.UI.exe";
/// `Tab` pressed right after typing waits at most this long for the suggestion: the
/// first suggestion comes ~160 ms after a key on a fast machine and ~200–230 ms (median) on a slower one.
pub const AWAIT_HINT_MS: u64 = 400;
/// How often exclusive full screen is asked about at most.
const FULLSCREEN_POLL_MS: u64 = 1_000;

/// The data sources around the loop that are not the hook, the field reader, the engine or the window.
/// They are made in the loop's thread, so none needs to be `Send`.
pub struct Services {
    pub context: Box<dyn ContextSource>,
    pub power: Box<dyn PowerSource>,
    /// Exclusive full-screen Direct3D, for quiet mode.
    pub fullscreen: Box<dyn FullscreenSource>,
    /// Cloud Rewrite, used only when the settings admit it.
    pub cloud: Box<dyn CloudRewriter>,
    /// `None`: no data directory, nothing is recorded or counted.
    pub store: Option<Box<dyn DataStore>>,
    /// Wall clock in Unix milliseconds: when a text is recorded and the day Statistics count words under.
    pub unix_ms: Box<dyn Fn() -> i64>,
}

/// DPI assumed when the field does not report one (100 %).
const DEFAULT_DPI: u32 = 96;

/// Left `Ctrl`: tapped while Alt is still held after an Alt-click on the icon, so the application does not open its
/// menu when Alt goes up with no key in between.
const SCAN_CTRL: u16 = 0x1D;
/// How long an Alt-click on the icon waits for Alt to go up before its plain `Tab` is dropped.
pub const ALT_CLICK_WAIT_MS: u64 = 3_000;
/// How long the caret must stay put after the field scrolled before the hidden suggestion comes back:
/// two field re-reads (`RECHECK_MS` apart while a suggestion is there) must agree.
pub const SCROLL_SETTLE_MS: u64 = 2 * RECHECK_MS;

/// The programs whose rule has «Improve Compatibility With This App» on, as `.exe` names. A site
/// rule names no program: its browser keeps its own setting.
pub fn compatibility_apps(settings: &suggest::Settings) -> Vec<String> {
    settings
        .rules
        .iter()
        .filter(|(_, rule)| rule.improve_compatibility)
        .filter_map(|(key, _)| match key {
            RuleKey::App(app) => Some(format!("{app}.exe")),
            RuleKey::Site(_) => None,
        })
        .collect()
}

/// What a request in the engine is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Suggestion,
    Alternatives,
    Synonyms,
    Score,
}

/// A request in the engine.
struct Asked {
    ticket: u64,
    kind: Kind,
    at: u64,
    shown: bool,
}

/// A `Tab` the hook holds while the suggestion it waits for is prepared.
#[derive(Debug, Clone)]
struct AwaitTab {
    lease: AcceptLease,
    deadline: u64,
    /// The text around the caret at the first reading after the key: the keys behind the `Tab` are held, so a later
    /// reading with other text or another caret is a click or an edit from outside, and the `Tab` was pressed before it.
    field: Option<(String, String)>,
}

struct PendingRewriteCheck {
    target: Target,
    lease: AcceptLease,
    requested_at: u64,
    deadline: u64,
}

/// `Backspace`: deletes one character before the caret when a fix, an emoji or a synonym replaces typed text.
const SCAN_BACKSPACE: u16 = 0x0E;
/// `Delete` (an extended key: the hook sends it with `KEYEVENTF_EXTENDEDKEY`, so NumLock does not turn it into a period).
const SCAN_DELETE: u16 = 0xE053;

pub struct Orchestrator<H, F, E, V> {
    hook: H,
    field: F,
    engine: E,
    view: V,
    events: Sender<RuntimeEvent>,
    suggester: Suggester,
    /// Engine request number -> ticket of the logic. Only live requests: a reply under any other number is stale.
    asked: HashMap<u64, Asked>,
    reading: Option<Reading>,
    last_seq: u64,
    /// A key went to the application at this time and no reading taken after it has come yet. Until then the hook
    /// keeps the snapshot it marked stale itself: a new one would let `Tab` act on text the key may have changed.
    key_at: Option<u64>,
    /// `key_at` was set in quiet mode, where no reading is asked after a key: the next reading itself
    /// has to lift the gate or ask that reading, or nothing ever would.
    key_unread: bool,
    /// Last unread input that could change text or selection; OS focus navigation
    /// invalidates key publication through key_at without invalidating a parked hint.
    possible_edit_at: Option<u64>,
    /// `Ctrl+D` came while a key that went to the application is not yet in a reading (`Ctrl+A`, then `Ctrl+D` at
    /// once): the capture waits for a reading made after that key, at most until this time.
    rewrite_due: Option<u64>,
    rewrite_check: Option<PendingRewriteCheck>,
    /// A quick second `Space` came while the first one is not yet in a reading: the period waits for a reading made
    /// after it, at most until this time, then the key goes to the application as an ordinary space.
    space_due: Option<(Chord, u64)>,
    published: Option<(KeySnapshot, writepilot_hook::PresentationChecks)>,
    recheck_at: Option<u64>,
    shown: Option<SuggestionFrame>,
    /// The hook owns this inline picture; absent overlay feedback is expected.
    hint_in_host: bool,
    /// Unsafe panel pixels were cleared for input. Model words cannot reveal
    /// them again until the field has validated the key's current source.
    hint_awaits_read: bool,
    hint_memory: crate::hint_memory::HintMemory,
    presentations: [Option<(Presentation, Target)>; 3],
    /// The suggestion frame behind the hint receipt of this generation, and where in its reply that frame starts.
    hint_lineage: Option<HintLineage>,
    /// Hidden wrap/native-space preparation has not produced a render receipt yet.
    hint_preparation_pending: bool,
    pending_shown_event: Option<(u64, u64)>,
    /// Clock reading when the visible suggestion appeared, for [`RuntimeEvent::SuggestionHidden`].
    shown_at: Option<u64>,
    /// A key of the user (passed or taken by the hook) came since the visible suggestion's text appeared: another text
    /// in its place is then the typing's, not a field that told its text twice.
    key_since_shown: bool,
    /// Clock reading of the input being handled.
    now: u64,
    /// The suggestion on screen no longer fits the typed text: it stays until the next one replaces it in place or
    /// until this clock reading, so a typed letter does not blink the hint off and on. It takes no
    /// keys: the logic dropped it.
    fading: Option<u64>,
    /// Accepted text is on its way into the field: its old pixels are cleared before input.
    /// Hold the remainder through partial readings and release the keyboard hold by this deadline.
    accept_hold: Option<u64>,
    accept_geometry: Option<AcceptedGeometry>,
    confirmed_remainder: Option<ConfirmedRemainder>,
    /// The rest of the suggestion that came during [`Self::accept_hold`], drawn when it ends.
    held_show: Option<String>,
    /// The hook thread holds the user's keys from the swallowed accepting key (`AcceptWord`/`AcceptAll`) on: released
    /// once, right after the paste, or at the end of the command when nothing was pasted.
    keys_held_for_accept: Option<AcceptLease>,
    await_tab: Option<AwaitTab>,
    /// The mouse wheel turned while `Tab` was accepted (after a UI test run): the rest of
    /// the suggestion is not drawn when the text lands, it comes back the way of a scroll.
    wheel_while_accepting: bool,
    pending_accept: Option<PendingAcceptance>,
    next_accept_id: u64,
    accept_release_wait: bool,
    accept_replay: bool,
    silence: Option<Option<Silence>>,
    field_status: Option<FieldStatus>,
    help: Option<(String, bool, bool)>,
    services: Services,
    sources: ContextSettings,
    positioning: Option<bool>,
    rewrite_tone: Tone,
    rewrite_length: Length,
    utc_offset_min: i32,
    recorder: Recorder,
    screen: ScreenContext,
    /// The capture under way and the field it was taken for.
    screen_field: Option<(u64, FieldKey)>,
    /// The clipboard text of the field it was read for.
    clipboard: Option<(FieldKey, String)>,
    recognizing: bool,
    power: PowerWatch,
    /// Stored texts, as the logic has them: the profile of a Rewrite is built from them.
    writing: Vec<Writing>,
    rewrite: Option<Session>,
    /// The Rewrite source last given to the hook.
    rewrite_source: Option<writepilot_core::keys::RewriteSource>,
    cloud: CloudSettings,
    /// Where the user dragged the suggestion strip (`Settings::strip_at`, or the last drop).
    strip_at: Option<(i32, i32)>,
    /// Numbers of cloud Rewrite requests.
    next_cloud_id: u64,
    /// The list last given to the hook and the field reader.
    compatibility: Vec<String>,
    /// The field the icon was last placed at: its rectangle, DPI and target.
    icon: Option<(Rect, u32, Target)>,
    /// An Alt-click on the icon waits for Alt to go up, until this time, to type a plain `Tab` into this field.
    alt_tab: Option<(u64, Target)>,
    /// The field's window is being moved or minimized: the foreground and focus windows of the field
    /// at the start. Nothing is drawn until the move ends or a reading of another window or focus comes.
    moving: Option<(isize, isize)>,
    /// The typo fix and the list last offered (typed text and fix; the list): drawn again where the field is after a
    /// move.
    fix: Option<(String, String)>,
    list: Option<List>,
    /// A fix or list was hidden for a move: the next reading after it draws them again.
    after_move: bool,
    /// The field scrolled under the caret: the caret's screen place changed while the text and the
    /// caret's place in it did not. The suggestion, fix and list are hidden until the caret stays put for
    /// [`SCROLL_SETTLE_MS`] inside the field.
    scroll: Option<ScrollWatch>,
    /// The next reading is the first after a window move: it is not compared with the one before the move.
    rebase_caret: bool,
    /// What the view was last told about screen capture.
    capture_hidden: Option<bool>,
    /// The font from the settings of the editor or terminal of the current field: its program and
    /// element, the settings file's modification time, the font. Read when the field changes or the file does.
    editor_font: Option<EditorFontCache>,
    /// Hidden layout/native space completed; redraw only from the next safe field reading.
    preview_redraw_after_read: bool,
    preview_status: Option<crate::NativePreviewStatus>,
    /// The last accepted reading says the focus has no field: not readable, and not because accessibility is off or
    /// needs setting up, and a reading taken after a key in that same field said so too
    /// ([`AbsentField`]). A focus change keeps it: the next reading decides.
    field_absent: bool,
    /// The field of the last accepted reading without a field, while that verdict waits for a reading after a key.
    absent: Option<AbsentField>,
    /// A program holds the screen in exclusive full-screen Direct3D, as of the last poll.
    fullscreen: bool,
    fullscreen_polled: Option<u64>,
    /// Quiet mode as last given to the hook and the field reader ([`Self::quiet_wanted`]).
    quiet: bool,
    /// The reader's code for the latest unreadable reading handed to the logic. The logic says
    /// [`RewritePass::Unreadable`] only from its current field, an unreadable reading is never held back
    /// (`Suggester::field_read`), so a pass for that reason rests on this reading; a readable reading after it does
    /// not clear it, because the hook may have decided on the snapshot published before that reading arrived.
    field_unreadable: Option<writepilot_field::UnreadableReason>,
    /// What the reader saw of the element of that same reading when its code is `NoTextField`.
    field_unreadable_element: Option<writepilot_field::NoTextFieldDetails>,
}

/// A scroll being watched: when the caret's screen place last changed, and whether the re-read at the
/// end of the settling time was asked for.
#[derive(Clone, Copy, Debug)]
struct ScrollWatch {
    changed_at: u64,
    read_asked: bool,
}

/// The same characters on both sides of the caret.
fn same_text(a: &writepilot_core::suggest::Field, b: &writepilot_core::suggest::Field) -> bool {
    a.before == b.before && a.after == b.after
}

/// The caret moved inside the field's rectangle by at least three logical pixels (smaller differences are the
/// reader's rounding). Measured from the field's top left corner: a field that moves or grows with its
/// text (a window or page moved, Telegram's input growing upward) carries the caret with it and is not a scroll.
fn caret_shifted(old: &writepilot_field::Geometry, new: &writepilot_field::Geometry) -> bool {
    let (Some(a), Some(b)) = (old.caret, new.caret) else { return false };
    let origin = |e: Option<writepilot_field::Rect>| e.map_or((0, 0), |e| (e.left, e.top));
    let ((ox, oy), (nx, ny)) = match (old.element, new.element) {
        (Some(_), Some(_)) => (origin(old.element), origin(new.element)),
        _ => ((0, 0), (0, 0)),
    };
    let min = (3 * new.dpi.unwrap_or(DEFAULT_DPI) as i32 / 96).max(2);
    ((a.left - ox) - (b.left - nx)).abs() >= min || ((a.top - oy) - (b.top - ny)).abs() >= min
}

/// The caret stands in the field's rectangle, where a suggestion can be drawn: the same rule the field reader accepts a
/// caret by ([`writepilot_field::caret_belongs_to_element`], a text line may reach past the element's frame).
/// A field without a rectangle cannot say otherwise; a reading without a caret has none to show.
fn caret_in_field(g: &writepilot_field::Geometry) -> bool {
    match (g.caret, g.element) {
        (Some(c), Some(e)) => writepilot_field::caret_belongs_to_element(e, c),
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// What a frame drawn as a continuation must match: the receipt it continues, that frame, and the reply number and
/// offset its text starts at (the hook's `Offered` coordinates).
struct HintLineage {
    generation: u64,
    frame: SuggestionFrame,
    anchor: (u64, usize),
}

/// Byte offsets in `text` where a word's content ends: after a non-space character, before a space or the end.
fn word_content_ends(text: &str) -> Vec<usize> {
    let mut ends = Vec::new();
    let mut previous_is_word = false;
    for (i, c) in text.char_indices() {
        if c.is_whitespace() && previous_is_word { ends.push(i); }
        previous_is_word = !c.is_whitespace();
    }
    if previous_is_word { ends.push(text.len()); }
    ends
}

/// `new` only lengthens `old` where it stands: everything but the text is the same and the old text is a byte prefix
/// of the new one (equal text too, a redraw of the same frame).
fn continues_in_place(old: &SuggestionFrame, new: &SuggestionFrame) -> bool {
    let mut same = old.clone();
    same.text.clone_from(&new.text);
    same == *new && new.text.starts_with(old.text.as_str())
}

struct EditorFontCache {
    field: (String, u64),
    stamp: Option<(std::path::PathBuf, std::time::SystemTime)>,
    font: crate::editor_fonts::EditorFont,
}

struct ConfirmedRemainder {
    geometry: AcceptedGeometry,
    probe: Option<AcceptCancellation>,
    retried: bool,
}

struct AcceptedGeometry {
    target: Target,
    prefix: String,
    original_chars: usize,
    after: String,
}

impl AcceptedGeometry {
    fn matches(&self, reading: &Reading) -> bool {
        self.matches_reading(reading, false)
    }

    fn matches_exactly(&self, reading: &Reading) -> bool {
        self.matches_reading(reading, true)
    }

    fn matches_reading(&self, reading: &Reading, exact: bool) -> bool {
        let field = &reading.field;
        let before = writepilot_replace::preview::canonical(&field.before);
        // The reader keeps a bounded suffix in long documents. Alignment must
        // include every accepted character and some original context; a match
        // of the accepted word alone cannot authorize drawing at this caret.
        let landed = writepilot_core::prompt::align(&self.prefix, &before).is_some_and(|(dropped, added)| {
            (!exact || added.is_empty()) && dropped <= self.original_chars.saturating_sub(self.original_chars.min(64))
        });
        self.target == reading.target && field.readable && !field.password && !field.composing
            && !field.has_selection && !field.read_only && landed
            && writepilot_replace::preview::canonical(&field.after) == self.after
    }
}

/// The fonts a frame may take besides the field's own.
#[derive(Debug, Clone, Default)]
pub(crate) struct FontChoice {
    /// The family the user chose for this app or site.
    pub user: Option<String>,
    /// The font in the settings of this editor or terminal.
    pub editor: Option<crate::editor_fonts::EditorFont>,
    /// Pixel positioning is enabled independently of OCR context; fit the source row only with this consent.
    pub screen: bool,
}

fn field_key(f: &Field) -> FieldKey {
    FieldKey {
        app: f.app.clone(),
        domain: f.domain.clone(),
        element: f.element,
    }
}

/// A reading said the focus has no field. The reading on a focus change can say so of a field that is
/// there (an Electron window clicked into, 21 November): quiet mode would then ask no reading after its keys and the
/// field would stay dead until the next focus change. So the verdict holds only once a reading taken after a key in
/// the same field says it too; until then each key is read as outside quiet mode.
struct AbsentField {
    target: writepilot_field::Target,
    field: FieldKey,
    /// The first key that went to the application after this field's reading without a field.
    key_at: Option<u64>,
}

/// The engine's request number an event belongs to.
fn event_id(e: &Event) -> Option<u64> {
    match e {
        Event::State(_) => None,
        Event::Word { id, .. }
        | Event::Token { id, .. }
        | Event::Finished { id, .. }
        | Event::Alternatives { id, .. }
        | Event::Scores { id, .. } => Some(*id),
    }
}

impl<H: KeyHook, F: FieldSource, E: Engine, V: SuggestionView> Orchestrator<H, F, E, V> {
    pub fn new(
        settings: Settings,
        mut hook: H,
        field: F,
        engine: E,
        view: V,
        services: Services,
        events: Sender<RuntimeEvent>,
    ) -> Self {
        hook.set_preview_clearer(view.input_clearer());
        let mut suggester = Suggester::new(settings.suggest);
        suggester.set_spellcheck_words(settings.spellcheck_words);
        suggester.set_context(settings.context);
        // the Rewrite window is WritePilot's own: the focus in it is not «another application»; it is
        // drawn by the window process `WritePilot.UI.exe`
        if let Some(exe) = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        {
            suggester.add_own_app(&exe);
        }
        suggester.add_own_app(UI_EXE);
        Orchestrator {
            hook,
            field,
            engine,
            view,
            events,
            suggester,
            asked: HashMap::new(),
            reading: None,
            last_seq: 0,
            key_at: None,
            key_unread: false,
            possible_edit_at: None,
            rewrite_due: None,
            rewrite_check: None,
            space_due: None,
            published: None,
            recheck_at: None,
            shown: None,
            hint_in_host: false,
            hint_awaits_read: false,
            hint_memory: crate::hint_memory::HintMemory::default(),
            presentations: [None, None, None],
            hint_lineage: None,
            hint_preparation_pending: false,
            pending_shown_event: None,
            shown_at: None,
            key_since_shown: false,
            now: 0,
            fading: None,
            accept_hold: None,
            accept_geometry: None,
            confirmed_remainder: None,
            held_show: None,
            keys_held_for_accept: None,
            await_tab: None,
            wheel_while_accepting: false,
            pending_accept: None,
            next_accept_id: 0,
            accept_release_wait: false,
            accept_replay: false,
            silence: None,
            field_status: None,
            help: None,
            services,
            sources: settings.sources,
            positioning: settings.positioning,
            rewrite_tone: settings.rewrite_tone,
            rewrite_length: settings.rewrite_length,
            utc_offset_min: settings.utc_offset_min,
            recorder: Recorder::new(),
            screen: ScreenContext::new(settings.sources),
            screen_field: None,
            clipboard: None,
            recognizing: false,
            power: PowerWatch::new(),
            writing: Vec::new(),
            rewrite: None,
            rewrite_source: None,
            moving: None,
            fix: None,
            list: None,
            after_move: false,
            scroll: None,
            rebase_caret: false,
            capture_hidden: None,
            editor_font: None,
            preview_redraw_after_read: false,
            preview_status: None,
            strip_at: settings.strip_at,
            cloud: settings.cloud,
            next_cloud_id: 0,
            compatibility: Vec::new(),
            icon: None,
            alt_tab: None,
            field_absent: false,
            absent: None,
            fullscreen: false,
            fullscreen_polled: None,
            quiet: false,
            field_unreadable: None,
            field_unreadable_element: None,
        }
    }

    /// Gives the hook and the field reader the programs of «Improve Compatibility With This App» when they changed.
    fn set_compatibility(&mut self) {
        let apps = compatibility_apps(self.suggester.settings());
        if apps != self.compatibility {
            self.hook.set_compatibility(apps.clone());
            self.field.set_compatibility(apps.clone());
            self.compatibility = apps;
        }
    }

    /// The store's state and texts, the first snapshot to the hook and the first reading of the focused field.
    pub fn start(&mut self) {
        if let Some(status) = self.services.store.as_ref().map(|s| s.status()) {
            self.emit(RuntimeEvent::Store(status));
        }
        self.reload_writing();
        let apps = compatibility_apps(self.suggester.settings());
        self.hook.set_compatibility(apps.clone());
        self.field.set_compatibility(apps.clone());
        self.compatibility = apps;
        self.set_capture();
        self.field.read_now();
        self.finish();
    }

    /// The view in or out of screen capture as the settings say, when that changed.
    fn set_capture(&mut self) {
        let hidden = self.suggester.settings().hide_from_capture;
        if self.capture_hidden != Some(hidden) {
            self.view.hide_from_capture(hidden);
            self.capture_hidden = Some(hidden);
        }
    }

    /// The loop ends: the visit of the current field ends with it (its text is recorded if it qualifies).
    pub fn stop(&mut self) {
        self.cancel_rewrite_check();
        self.hint_memory.clear();
        // Revoke model/transport work before native cleanup can wait on a host.
        // Late replies no longer own a session or a suggestion ticket.
        self.close_dropped_rewrite();
        for (id, _) in self.asked.drain() { self.engine.cancel(id); }
        self.cancel_acceptance(true, AcceptanceCancelReason::Shutdown, self.now);
        self.hook.stop_preview();
        let sample = self.recorder.on_focus_lost(self.suggester.settings());
        self.record(sample);
    }

    /// Typo dictionaries: typos are checked from the next field reading on.
    pub fn set_speller(&mut self, speller: Arc<Speller>) {
        self.suggester.set_speller(speller);
    }

    pub fn apply(&mut self, settings: Settings, now: u64) {
        self.cancel_rewrite_check();
        let old_positioning = self.positioning.unwrap_or(self.sources.screen);
        self.hint_memory.clear();
        self.hook.clear_preview();
        if self.pending_accept.is_some() || self.probing_remainder() {
            self.cancel_acceptance(true, AcceptanceCancelReason::SettingsChanged, now);
            let fx = self.suggester.on_insert_failed(false);
            self.run(fx, now);
        }
        let (old, new) = (self.sources, settings.sources);
        self.sources = new;
        self.positioning = settings.positioning;
        let positioning_changed = old_positioning != self.positioning.unwrap_or(new.screen);
        self.screen.set_settings(new);
        self.rewrite_tone = settings.rewrite_tone;
        self.rewrite_length = settings.rewrite_length;
        self.utc_offset_min = settings.utc_offset_min;
        self.cloud = settings.cloud;
        let strip_moved = self.strip_at != settings.strip_at;
        self.strip_at = settings.strip_at;
        let (forget_screen, forget_clipboard) =
            (old.screen && !new.screen, old.clipboard && !new.clipboard);
        if forget_screen {
            self.screen_field = None;
        }
        if forget_clipboard {
            self.clipboard = None;
        }
        self.suggester.set_context(settings.context);
        self.suggester.set_spellcheck_words(settings.spellcheck_words.clone());
        if let Some(session) = self.rewrite.as_mut() { session.ctx.spellcheck_words = settings.spellcheck_words; }
        let mut fx = self.suggester.set_settings(settings.suggest, now);
        self.set_compatibility();
        self.set_capture();
        if forget_screen || forget_clipboard {
            fx.extend(
                self.suggester
                    .forget_context(forget_screen, forget_clipboard, now),
            );
        }
        self.run(fx, now);
        if forget_screen || forget_clipboard {
            self.forget_rewrite_sources(forget_screen, forget_clipboard);
        }
        if positioning_changed { self.reposition(); }
        // «return the strip to the caret» in the settings: a shown strip moves at once
        if strip_moved && let Some(list) = self.list.clone().filter(|l| l.kind == writepilot_core::suggest::ListKind::Strip) {
            self.draw_list(list);
        }
        self.refresh_rewrite_profile();
        self.report_recognizing(now);
        self.finish();
    }

    /// A source turned off leaves the open Rewrite too: its next request (another action, a restart) must not carry the
    /// screen or clipboard text captured before. A request under way that carried it is asked again without.
    fn forget_rewrite_sources(&mut self, screen: bool, clipboard: bool) {
        let Some(s) = self.rewrite.as_mut() else {
            return;
        };
        let mut changed = false;
        if screen && !s.ctx.screen.is_empty() {
            s.ctx.screen.clear();
            changed = true;
        }
        if clipboard && !s.ctx.clipboard.is_empty() {
            s.ctx.clipboard.clear();
            changed = true;
        }
        if changed && s.running.is_some() {
            let action = s.action.clone();
            if let Err(reason) = self.ask_rewrite(action) {
                self.emit(RuntimeEvent::RewriteFailed { reason });
            }
        }
    }

    /// The engine has a request whose replies are awaited.
    pub fn engine_busy(&self) -> bool {
        !self.asked.is_empty()
    }

    pub(crate) fn poll_interval_ms(&self, now: u64) -> u64 {
        // A buffered key may be waiting on the worker or the renderer, even with an idle engine.
        let accepting = self.keys_held_for_accept.is_some_and(|lease| now < lease.deadline_ms) || self.await_tab.is_some();
        if self.engine_busy() || accepting {
            crate::BUSY_POLL_MS
        } else {
            crate::IDLE_POLL_MS
        }
    }

    /// When the next field re-read is due.
    pub fn next_wake(&self) -> Option<u64> {
        let scroll_due = self.scroll.filter(|w| !w.read_asked).map(|w| w.changed_at + SCROLL_SETTLE_MS);
        [self.recheck_at, self.rewrite_due, self.rewrite_check.as_ref().map(|p| p.deadline), self.fading, self.accept_hold, self.space_due.map(|(_, t)| t), scroll_due, self.await_tab.as_ref().map(|w| w.deadline)].into_iter().flatten().min()
    }

    pub fn on_hook(&mut self, event: HookEvent, now: u64) {
        self.now = now;
        // The hook can observe the render ack before the next runtime poll.
        // Record that actual showing before processing its accepting command.
        self.poll_presentations();
        let event = match event {
            HookEvent::RewriteCheck { source, lease } => {
                self.cancel_rewrite_check();
                if self.pending_accept.is_some() || self.keys_held_for_accept.is_some() {
                    self.pass_rewrite_key(lease, RewritePass::RecheckUnavailable);
                    return;
                }
                let identified_source = source.as_ref().filter(|target| !target.element_id.is_empty());
                if let Some(reading) = self.reading.as_ref()
                    && let Some(source) = identified_source
                {
                    if source.foreground != reading.target.foreground || source.focus != reading.target.focus
                        || source.pid != reading.target.pid || source.element_id != reading.target.element_id
                    {
                        self.pass_rewrite_key(lease, RewritePass::RecheckUnavailable);
                        return;
                    }
                    if !self.suggester.keys().rewrite_field {
                        let reason = self.suggester.keys().rewrite_block.unwrap_or(RewritePass::NoField);
                        self.pass_rewrite_key(lease, reason);
                        return;
                    }
                    if !self.hook.accept_lease_valid(lease) {
                        self.pass_rewrite_key(lease, RewritePass::RecheckUnavailable);
                        return;
                    }
                    self.rewrite_check = Some(PendingRewriteCheck {
                        target: reading.target.clone(), lease, requested_at: now,
                        deadline: (now + REWRITE_SETTLE_MS).min(lease.deadline_ms),
                    });
                    self.field.read_now();
                } else { self.pass_rewrite_key(lease, RewritePass::RecheckUnavailable); }
                return;
            }
            HookEvent::AcceptContinuation { previous, next } => {
                let Some(remainder) = self.confirmed_remainder.as_mut()
                    .filter(|r| self.keys_held_for_accept == Some(previous) && r.probe.is_some())
                else {
                    if let Some((lease, _)) = next { self.hook.finish_accept(lease, false); }
                    return;
                };
                let probe = remainder.probe.take().unwrap();
                let retried = remainder.retried;
                // A declined press returns through ordinary replay, even
                // if presentation fails and would normally retry the probe.
                remainder.retried |= next.is_some();
                if let Some((lease, command)) = next {
                    self.keys_held_for_accept = Some(lease);
                    if !probe.cancelled() && self.hook.accept_lease_valid(lease)
                        && self.current_remainder_accepts(&command) {
                        self.confirmed_remainder = None;
                        self.accept_release_wait = false;
                        self.held_show = None;
                        // Use the normal command, worker, clearance and accounting path.
                        self.key_since_shown = true;
                        self.handle_command(command, now, Some(lease));
                        return;
                    }
                }
                if !retried { self.release_accept_hold(); }
                self.finish();
                return;
            }
            HookEvent::AcceptCommand { command: Command::AwaitHint { .. }, lease, .. } => {
                // the key waits for the suggestion; any acceptance or wait already going on keeps the
                // order of keys, so this one is the application's
                if self.pending_accept.is_some() || self.keys_held_for_accept.is_some() || self.await_tab.is_some() {
                    self.hook.finish_accept(lease, true);
                    return;
                }
                self.await_tab = Some(AwaitTab { lease, deadline: now.saturating_add(AWAIT_HINT_MS).min(lease.deadline_ms), field: None });
                self.settle_await_tab(now);
                return;
            }
            HookEvent::AcceptCommand { snapshot, command, lease } => {
                if self.pending_accept.is_some() {
                    self.hook.finish_accept(lease, true);
                    return;
                }
                self.keys_held_for_accept = Some(lease);
                HookEvent::Command { snapshot, command }
            }
            event => event,
        };
        if matches!(event, HookEvent::Command { .. } | HookEvent::KeyPassed { .. }) {
            self.key_since_shown = true;
        }
        match event {
            HookEvent::Command { command: Command::DoubleSpace { key }, .. } if self.key_at.is_some() => {
                // the reading so far may not hold the first Space: the period would take the wrong character's place;
                // keys pressed meanwhile wait for it
                self.hook.hold_keys(SPACE_HOLD_MS);
                self.space_due = Some((key, now + SPACE_SETTLE_MS));
                self.field.read_now();
            }
            HookEvent::Command { command: command @ Command::DoubleSpace { .. }, .. } => {
                self.hook.hold_keys(SPACE_HOLD_MS);
                let fx = self.suggester.on_command(command, now);
                self.run(fx, now);
                self.hook.release_keys();
            }
            HookEvent::Command { command, .. } => self.handle_command(command, now, None),
            event @ (HookEvent::KeyPassed { .. } | HookEvent::FocusNavigation { .. }) => {
                let (at_ms, possible_edit) = match event {
                    HookEvent::KeyPassed { at_ms } => (at_ms, true),
                    HookEvent::FocusNavigation { at_ms } => (at_ms, false),
                    _ => unreachable!(),
                };
                if self.pending_accept.is_some() || self.probing_remainder() {
                    self.cancel_acceptance(false, AcceptanceCancelReason::KeyPassed, now);
                    let fx = self.suggester.on_insert_failed(false);
                    self.run(fx, now);
                }
                if let Some((key, _)) = self.space_due.take() {
                    // a key pressed before the hold began is already in the field after the first Space: no period,
                    // the Space is ordinary
                    self.run(vec![Effect::SendKey(key)], now);
                    self.hook.release_keys();
                }
                self.key_at = Some(self.key_at.map_or(at_ms, |t| t.max(at_ms)));
                if possible_edit {
                    self.suggester.on_key_typed();
                    self.expect_edit(at_ms);
                }
                // quiet mode: no field to read after a key; focus changes are still read, and the next
                // reading settles the key's gate (`settle_unread_key`)
                if let Some(absent) = self.absent.as_mut() && absent.key_at.is_none() { absent.key_at = Some(at_ms); }
                if self.quiet { self.key_unread = true; } else { self.field.read_after_key(); self.key_unread = false; }
            }
            HookEvent::AcceptCommand { .. } | HookEvent::AcceptContinuation { .. } | HookEvent::RewriteCheck { .. } => unreachable!("normalized above"),
            HookEvent::State(state) => {
                if matches!(state, HookState::Installed | HookState::Reinstalled { .. }) {
                    // a hook thread that started again holds no snapshot of ours
                    self.published = None;
                }
                self.emit(RuntimeEvent::Hook(state));
            }
            HookEvent::Scroll { .. } => {
                let fix_or_list_presenting = self.presentations[PresentationKind::Fix as usize..].iter().flatten()
                    .any(|(receipt, _)| matches!(receipt.status(), PresentationStatus::Pending | PresentationStatus::Visible));
                if self.accepting() { self.wheel_while_accepting = true; }
                if !self.hint_suspended() && !self.motion_exempt() && (self.shown.is_some() || fix_or_list_presenting) {
                    self.hook.clear_preview();
                    self.hide_for_motion(HideReason::FieldScrolled);
                    self.scroll = Some(ScrollWatch { changed_at: now, read_asked: false });
                }
            }
            HookEvent::Notice(notice) => self.emit(RuntimeEvent::HookNotice(notice)),
            HookEvent::RewriteKeyPassed(reason) => self.emit_rewrite_passed(reason),
            HookEvent::Barrier(state) => self.emit(RuntimeEvent::InputBarrier(state)),
        }
        self.finish();
    }

    fn handle_command(&mut self, command: Command, now: u64, continuation: Option<AcceptLease>) {
        if matches!(command, Command::ToggleApp | Command::ToggleGlobal) { self.hint_memory.clear(); }
        let fx = self.suggester.on_command(command, now);
        if let Some(lease) = continuation
            && fx.iter().any(|effect| matches!(effect, Effect::Insert { .. }))
        {
            self.hook.start_continuation(lease);
        }
        self.run(fx, now);
        // Publish the current offer before releasing the FIFO back to the hook.
        self.finish();
        if self.pending_accept.is_none() { self.release_keys_held_for_accept(); }
    }

    fn trace_hint(&mut self, stage: crate::HintTrace, ticket: Option<u64>) {
        if let Some(reading) = &self.reading {
            self.view.hint_trace(reading, stage, ticket);
        }
    }

    pub fn on_reading(&mut self, mut reading: Reading, now: u64) {
        self.now = now;
        if reading.seq <= self.last_seq {
            self.view.hint_trace(&reading, crate::HintTrace::Skipped("stale_read"), None);
            return; // the reading predates an accepted reading or focus-invalidation barrier
        }
        if !self.hook.project_preview(&mut reading) {
            self.view.hint_trace(&reading, crate::HintTrace::Skipped("preview_projection"), None);
            self.field.read_after_key();
            return;
        }
        self.confirm_absent(&reading);
        // before this reading's effects: back in a field, the hook leaves quiet mode before anything is shown
        self.apply_quiet();
        let target_changed = self.reading.as_ref().is_some_and(|old| old.target != reading.target
            || field_key(&old.field) != field_key(&reading.field));
        let source_changed = target_changed || self.reading.as_ref().is_some_and(|old| old.source_lease != reading.source_lease);
        let new_source = source_changed || self.reading.is_none();
        let context_changed = self.reading.as_ref().is_some_and(|old| !same_text(&old.field, &reading.field));
        let geometry_changed = self.reading.as_ref().is_none_or(|old|
            old.geometry.caret != reading.geometry.caret || old.geometry.line_step != reading.geometry.line_step);
        if let Some(pending) = self.pending_accept.as_mut() {
            let same_target = pending.request.target == reading.target && !source_changed;
            let context_changed = reading.field.before != pending.request.before
                || reading.field.after != pending.request.after || reading.field.has_selection
                || reading.field.composing || !reading.field.readable || reading.field.read_only;
            if same_target && !(context_changed && pending.request.cancellation.cancel_before_mutation()) {
                // A mutation already claimed by the hook can explain the changed text.
                // Keep its latest geometry/fonts until the worker reports the outcome.
                self.last_seq = reading.seq;
                self.reading = Some(reading.clone());
                pending.reading = Some(reading);
                self.finish();
                return;
            }
            let reason = if same_target {
                AcceptanceCancelReason::ReadingContextChanged {
                    before_changed: reading.field.before != pending.request.before,
                    after_changed: reading.field.after != pending.request.after,
                    selection_present: reading.field.has_selection,
                    composing: reading.field.composing,
                    unreadable: !reading.field.readable,
                    read_only: reading.field.read_only,
                }
            } else { AcceptanceCancelReason::ReadingTargetChanged };
            self.cancel_acceptance(same_target, reason, now);
            let fx = self.suggester.on_insert_failed(false);
            self.run(fx, now);
        }
        if source_changed {
            // Preserve the acceptance diagnostic above; do not briefly hide/re-place the icon between two readings.
            self.focus_barrier(reading.seq, now, false, target_changed);
        }
        self.last_seq = reading.seq;
        // a minimized window sends no end of the move: a reading of another window or focus ends it
        let at = (reading.target.foreground, reading.target.focus);
        if self.moving.is_some_and(|m| m != at) {
            self.moving = None;
        }
        let key_at = self.key_at;
        let possible_edit_at = self.possible_edit_at;
        if self.key_at.is_some_and(|t| reading.at_ms >= t) {
            self.key_at = None;
        }
        if self.possible_edit_at.is_some_and(|t| reading.at_ms >= t) {
            self.possible_edit_at = None;
        }
        self.report_field(&reading);
        let field = reading.field.clone();
        let sample = self.recorder.on_field(&field, self.suggester.settings());
        self.record(sample);
        if let Some(remainder) = &self.confirmed_remainder
            && !remainder.geometry.matches_exactly(&reading)
            && let Some(probe) = &remainder.probe
        {
            probe.cancel();
        }
        let geometry_ready = self.accept_geometry.as_ref().is_some_and(|expected| expected.matches(&reading));
        self.watch_caret(&reading, source_changed, now);
        if !reading.field.readable {
            self.field_unreadable = reading.unreadable_reason();
            self.field_unreadable_element = reading.no_text_field_details();
        }
        self.reading = Some(reading);
        let held = self.suggester.held_readings();
        let saved = self.reading.as_ref().and_then(|reading| self.hint_memory.take(reading));
        let restored = saved.and_then(|(id, snapshot)| self.suggester.resume_suggestion(field.clone(), snapshot, now).map(|fx| (id, fx)));
        let fx = if let Some((entry, fx)) = restored {
            self.trace_hint(crate::HintTrace::Restore { entry }, self.suggester.shown_offer().map(|s| s.0));
            self.emit(RuntimeEvent::SuggestionMemory { entry, restored: true });
            fx
        } else { self.suggester.on_field(field, now) };
        let reading_held = self.suggester.held_readings() > held;
        if new_source || context_changed || geometry_changed || key_at.is_some() || reading_held {
            self.trace_hint(crate::HintTrace::Read {
                source_changed: new_source, context_changed, after_input: key_at.is_some(), silence: self.suggester.silence(),
                held: reading_held,
            }, self.suggester.shown_offer().map(|s| s.0));
        }
        if reading_held {
            // the reading does not show the key yet: the hook gets no snapshot (Tab would type the hint's text from
            // before the key, the space in it a second time) until the reading after the key that is taken
            self.key_at = key_at;
            self.possible_edit_at = possible_edit_at;
            self.emit(RuntimeEvent::ReadingHeld);
        }
        if self.possible_edit_at.is_none() { self.hint_awaits_read = false; }
        self.settle_unread_key();
        let completed = fx.iter().any(|effect| matches!(effect, Effect::Completed { .. }));
        self.run(fx, now);
        if geometry_ready && let Some(geometry) = self.accept_geometry.take()
            && completed && self.accept_release_wait && self.key_at.is_none()
        {
            self.confirmed_remainder = Some(ConfirmedRemainder { geometry, probe: None, retried: false });
            if self.probe_confirmed_remainder() {
                self.accept_hold = None;
            }
        }
        if (completed && self.accept_hold.is_some())
            || (geometry_ready && self.held_show.is_some() && !self.probing_remainder())
        {
            self.release_accept_hold();
        }
        if self.key_at.is_none() {
            self.start_due_rewrite(now);
            if let Some((key, _)) = self.space_due.take() {
                let fx = self.suggester.on_command(Command::DoubleSpace { key }, now);
                self.run(fx, now);
                self.hook.release_keys();
            }
        }
        self.enter_sources(now);
        self.reposition();
        self.redraw_after_move();
        self.report_recognizing(now);
        self.finish();
        self.check_rewrite_after_read(now);
    }

    /// Sets [`Self::field_absent`] from an accepted reading: a reading with a field clears it; one without a field
    /// holds it once a reading taken after a key in the same field said so as well ([`AbsentField`]).
    fn confirm_absent(&mut self, reading: &Reading) {
        if !reading.no_field || reading.accessibility_off || reading.accessibility_setup_needed {
            self.field_absent = false;
            self.absent = None;
            return;
        }
        let field = field_key(&reading.field);
        let same = self.absent.as_ref().is_some_and(|absent| absent.target == reading.target && absent.field == field);
        if !same {
            // the verdict of another field does not carry over: a new field starts unconfirmed
            self.field_absent = false;
            self.absent = Some(AbsentField { target: reading.target.clone(), field, key_at: None });
        } else if !self.field_absent
            && self.absent.as_ref().and_then(|absent| absent.key_at).is_some_and(|key| reading.at_ms >= key)
        {
            self.field_absent = true;
        }
    }

    /// A key passed in quiet mode left the gate `key_at` with no reading asked after it; this reading
    /// came from before the key. Still quiet and the reading has no field: its snapshot holds nothing a key could make
    /// stale (no suggestion, no Rewrite, no double space) and no reading will come to lift the gate, so it is lifted
    /// now and the hook gets the snapshot with the toggles. Quiet mode is over: the reading may not show the key, so
    /// the gate stays and the reading after the key is asked now, as outside quiet mode at the key itself. Quiet over a
    /// readable field (exclusive full screen) keeps the gate without a reading: its end reads the field anyway.
    fn settle_unread_key(&mut self) {
        if !self.key_unread { return; }
        if self.key_at.is_none() { self.key_unread = false; return; }
        if !self.quiet_wanted() {
            self.field.read_after_key();
            self.key_unread = false;
        } else if self.field_absent {
            self.key_at = None;
            self.possible_edit_at = None;
            self.key_unread = false;
        }
    }

    /// Windows changed the focused source before its UIA lookup completed. A
    /// missing new Reading cannot authorize the old surface or its model ticket.
    fn park_hint(&mut self) {
        if self.pending_accept.is_some() || self.keys_held_for_accept.is_some() || self.accept_hold.is_some()
            || self.accept_geometry.is_some() || self.possible_edit_at.is_some() || self.space_due.is_some()
            || self.rewrite.is_some() || self.fading.is_some() || self.fix.is_some() || self.list.is_some() { return; }
        let Some(reading) = self.reading.as_ref() else { return; };
        if self.shown.is_none() || !self.presentations[0].as_ref().is_some_and(|(receipt, target)|
            *target == reading.target && receipt.status() == PresentationStatus::Visible) { return; }
        let Some(snapshot) = self.suggester.suspend_suggestion() else { return; };
        if let Some(entry) = self.hint_memory.park(reading, snapshot) {
            self.trace_hint(crate::HintTrace::Park { entry }, self.suggester.shown_offer().map(|s| s.0));
            self.emit(RuntimeEvent::SuggestionMemory { entry, restored: false });
        }
    }

    pub fn on_focus_changed(&mut self, seq: u64, now: u64) {
        self.focus_barrier(seq, now, true, true);
    }

    fn focus_barrier(&mut self, seq: u64, now: u64, finish: bool, record_leave: bool) {
        if seq <= self.last_seq { return; }
        // Different editors can share one native focus HWND. Once the source changed,
        // the old shortcut cannot be returned based on that HWND alone.
        self.cancel_rewrite_check();
        self.trace_hint(crate::HintTrace::FocusLeft, self.suggester.shown_offer().map(|s| s.0));
        self.park_hint();
        self.last_seq = seq;
        self.now = now;
        let accepting = self.pending_accept.is_some() || self.keys_held_for_accept.is_some();
        self.cancel_acceptance(false, AcceptanceCancelReason::FocusChanged, now);
        // A generic double-space hold can replay independently of acceptance.
        // Its replay must observe an empty offer before the hold is released.
        self.hook.publish(KeySnapshot::default());
        self.give_back_awaited_tab();
        self.published = None;
        self.hook.clear_preview();
        for presentation in &mut self.presentations {
            if let Some((receipt, _)) = presentation.take() { receipt.revoke(); }
        }
        self.reading = None;
        self.key_at = None;
        self.key_unread = false;
        self.possible_edit_at = None;
        // `Ctrl+D` deferred its capture to the next reading: no window will open for it now, so the logic leaves the
        // Rewrite mode it entered with the command (its silence and its `Enter`/`Tab`)
        let rewrite_dropped = self.rewrite_due.take().is_some() && self.rewrite.is_none();
        if self.space_due.take().is_some() { self.hook.release_keys(); }
        self.alt_tab = None;
        self.recheck_at = None;
        self.moving = None;
        self.after_move = false;
        self.scroll = None;
        self.rebase_caret = false;
        self.preview_redraw_after_read = false;
        self.hint_in_host = false;
        self.hint_awaits_read = false;
        self.pending_shown_event = None;
        self.fading = None;
        // Force-clear even a surface already released to its ordinary fade.
        self.view.hide_at_once();
        let mut fx = if accepting { self.suggester.on_insert_failed(false) } else { self.suggester.on_focus_lost() };
        if rewrite_dropped { fx.extend(self.suggester.rewrite_finished(now)); }
        self.run(fx, now);
        // A previous text-change fade can outlive the Suggester's logical offer.
        // The focus barrier also removes that surface, without its normal fade.
        self.fix = None;
        if self.list.take().is_some() { self.view.hide_list(); }
        if self.shown.take().is_some() { self.hidden(HideReason::FocusLost); }
        self.screen.on_focus_lost();
        self.screen_field = None;
        self.clipboard = None;
        // A missing/reissued lifetime proof revokes hint/input authority, but does not mean the
        // user left this recording visit. In particular it must preserve Recorder::forget().
        if record_leave {
            let sample = self.recorder.on_focus_lost(self.suggester.settings());
            self.record(sample);
        }
        self.report_recognizing(now);
        if finish { self.finish(); }
    }

    /// The field's window began to move or to be minimized: the suggestion, its panel, the fix, the
    /// list and the field icon are hidden at once, the suggestion and offers themselves stay. Hidden, they give no
    /// keys (`Tab` does not type text that is not on screen).
    pub fn on_window_moving(&mut self, now: u64) {
        self.hook.clear_preview();
        if self.pending_accept.is_some() || self.probing_remainder() {
            self.cancel_acceptance(false, AcceptanceCancelReason::WindowMoving, now);
            let fx = self.suggester.on_insert_failed(false);
            self.run(fx, now);
        }
        self.now = now;
        self.rebase_caret = true;
        if self.moving.is_none() {
            self.moving = Some(self.reading.as_ref().map_or((0, 0), |r| (r.target.foreground, r.target.focus)));
            self.hide_for_motion(HideReason::WindowMoving);
        }
        self.finish();
    }

    /// The move ended: the field is read again and the next reading draws everything where the field is now.
    pub fn on_window_moved(&mut self, _now: u64) {
        if self.moving.take().is_some() {
            self.field.read_now();
        }
        self.finish();
    }

    /// Nothing is drawn while the field's window moves or its text scrolls under the caret.
    fn hint_suspended(&self) -> bool {
        self.moving.is_some() || self.scroll.is_some()
    }

    /// What is not a scroll of the user's, for a shifted caret and for the mouse wheel alike: the
    /// time `Tab` is accepted, a hint drawn in the field itself (it scrolls with the text; clearing it would change the
    /// host's text and height), and our own blank lines in the host, which may scroll its text.
    fn motion_exempt(&self) -> bool {
        self.accepting() || self.hint_in_host || self.preview_redraw_after_read
            || self.preview_status.is_some_and(|status| status.active || status.lines > 0)
    }

    /// Accepted text is on its way into the field, from the accepting key until its rest is drawn.
    fn accepting(&self) -> bool {
        self.pending_accept.is_some() || self.keys_held_for_accept.is_some() || self.accept_hold.is_some()
            || self.accept_geometry.is_some()
    }

    /// Hides the suggestion, its panel, the fix and the list at once, keeping them: hidden, they
    /// give no keys; the next steady reading draws them again.
    fn hide_for_motion(&mut self, reason: HideReason) {
        self.fading = None;
        // at once, without the fade-out: a hint fading on the old place while the text goes looked broken
        // (hiding at once wins over the fade-out here)
        if self.shown.is_some() || self.fix.is_some() {
            self.view.hide_at_once();
        }
        if self.shown.take().is_some() {
            self.hidden(reason);
            self.suggester.set_suggestion_drawn(false);
        }
        if self.fix.is_some() {
            self.suggester.set_fix_drawn(false);
            self.after_move = true;
        }
        if self.list.is_some() {
            self.view.hide_list();
            self.suggester.set_list_drawn(false);
            self.after_move = true;
        }
    }

    /// Compares the new reading with the one before.
    ///
    /// Scroll: the same text, the caret at the same place in it, but on another place of the screen, with the window
    /// not moving: the text scrolled (wheel, scroll bar, keys that scroll). The suggestion would jump to the new caret
    /// with each re-read (a «teleport»); it is hidden at once instead and comes
    /// back once the caret has stayed put for [`SCROLL_SETTLE_MS`] inside the field. Any change of the text or of the
    /// caret's place in it ends the watch: that is typing or a click, which have their own paths (a click inside the
    /// text gets no suggestion until the user types there, in the logic).
    fn watch_caret(&mut self, reading: &Reading, source_changed: bool, now: u64) {
        let rebase = std::mem::take(&mut self.rebase_caret) || self.moving.is_some();
        if self.moving.is_some() { self.rebase_caret = true; }
        let Some(old) = self.reading.as_ref().filter(|_| !source_changed) else {
            self.scroll = None;
            return;
        };
        let (old_field, new_field) = (&old.field, &reading.field);
        if !same_text(old_field, new_field) {
            self.scroll = None;
            return;
        }
        let shifted = caret_shifted(&old.geometry, &reading.geometry);
        if let Some(watch) = self.scroll.as_mut() {
            if shifted {
                *watch = ScrollWatch { changed_at: now, read_asked: false };
            } else if now >= watch.changed_at + SCROLL_SETTLE_MS && caret_in_field(&reading.geometry) {
                // steady and visible: the reading's `reposition` and `redraw_after_move` draw everything again
                self.scroll = None;
                self.after_move = true;
            }
            return;
        }
        if shifted && !rebase && !self.motion_exempt() {
            self.hook.clear_preview();
            self.hide_for_motion(HideReason::FieldScrolled);
            self.scroll = Some(ScrollWatch { changed_at: now, read_asked: false });
        }
    }

    /// The fix and the list hidden for a move, drawn again with the geometry just read.
    fn redraw_after_move(&mut self) {
        if self.hint_suspended() || !std::mem::take(&mut self.after_move) {
            return;
        }
        if let Some((typed, fix)) = self.fix.clone() {
            self.draw_fix(typed, fix);
        }
        if let Some(list) = self.list.clone() {
            self.draw_list(list);
        }
    }

    fn draw_fix(&mut self, typed: String, fix: String) {
        self.fix = Some((typed.clone(), fix.clone()));
        // the fix and the suggestion share the window: a suggestion fading after a typed letter goes
        // now, or `reposition` would draw it over the fix and its timer would hide the window with the fix
        if self.fading.take().is_some() && self.shown.take().is_some() {
            self.view.hide();
            self.hidden(HideReason::TextChanged);
        }
        if self.hint_suspended() {
            self.after_move = true;
            self.suggester.set_fix_drawn(false);
            return;
        }
        let choice = self.font_choice();
        if let Some(r) = self.reading.as_ref() {
            let frame = frame(fix, r, &choice);
            let drawn = self.view.can_show(&frame);
            if drawn {
                self.view.show_fix(&frame, &typed);
                self.track_presentation(PresentationKind::Fix);
            } else {
                self.view.hide_fix();
            }
            self.suggester.set_fix_drawn(false);
        }
    }

    fn draw_list(&mut self, list: List) {
        self.list = Some(list.clone());
        if self.hint_suspended() {
            self.after_move = true;
            self.suggester.set_list_drawn(false);
            return;
        }
        if let Some(r) = self.reading.as_ref() {
            let g = &r.geometry;
            let frame = ListFrame {
                list,
                caret: g.caret.map(rect),
                field: g.element.map(rect),
                dpi: g.dpi.unwrap_or(DEFAULT_DPI),
                strip_at: self.strip_at,
            };
            let drawn = view::to_list_request(&frame).is_some();
            if drawn {
                self.view.show_list(&frame);
                self.track_presentation(PresentationKind::List);
            } else {
                self.view.hide_list();
            }
            self.suggester.set_list_drawn(false);
        }
    }

    /// The capture `Ctrl+D` deferred ([`Self::rewrite_due`]) runs now, if it is still wanted.
    fn start_due_rewrite(&mut self, now: u64) {
        if self.rewrite_due.take().is_some() {
            let fx = self.start_rewrite(now);
            self.run(fx, now);
        }
    }

    fn cancel_rewrite_check(&mut self) {
        if let Some(pending) = self.rewrite_check.take() {
            self.pass_rewrite_key(pending.lease, RewritePass::RecheckUnavailable);
        }
    }

    /// The Rewrite key captured for a recheck goes back to the application; the log says why.
    fn pass_rewrite_key(&mut self, lease: AcceptLease, reason: RewritePass) {
        self.hook.finish_accept(lease, false);
        self.emit_rewrite_passed(reason);
    }

    /// The Rewrite key went to the application; an unreadable field also names the reading's branch.
    fn emit_rewrite_passed(&mut self, reason: RewritePass) {
        let unreadable = (reason == RewritePass::Unreadable).then_some(self.field_unreadable).flatten();
        let element = (unreadable == Some(writepilot_field::UnreadableReason::NoTextField))
            .then_some(self.field_unreadable_element).flatten();
        self.emit(RuntimeEvent::RewriteKeyPassed(reason, unreadable, element));
    }

    fn check_rewrite_after_read(&mut self, now: u64) {
        let Some(pending) = self.rewrite_check.as_ref() else { return; };
        let Some(reading) = self.reading.as_ref() else { return; };
        if reading.at_ms < pending.requested_at || self.key_at.is_some() { return; }
        if reading.target != pending.target || now >= pending.deadline
            || !self.hook.accept_lease_valid(pending.lease)
        {
            self.cancel_rewrite_check();
            return;
        }
        let keys = self.suggester.keys();
        let allowed = keys.rewrite;
        if !allowed {
            self.emit_rewrite_passed(keys.rewrite_block.unwrap_or(RewritePass::NoField));
        }
        if allowed {
            let fx = self.suggester.on_command(Command::Rewrite, now);
            self.run(fx, now);
            self.finish();
        }
        if let Some(pending) = self.rewrite_check.take() {
            self.hook.finish_rewrite_shortcut(&pending.target, pending.lease, !allowed || self.rewrite.is_none());
        }
    }

    /// A field other than the current one was entered: the screen capture and the clipboard for it.
    fn enter_sources(&mut self, now: u64) {
        let Some(r) = self.reading.as_ref() else {
            return;
        };
        let (f, target) = (r.field.clone(), r.target.clone());
        let area = r.geometry.element.or(r.geometry.caret).map(rect);
        let rule = self.suggester.settings().rule(&f.app, f.domain.as_deref());
        let entered = self.screen.on_field(&f, target.foreground as usize as u64, &rule, now);
        let key = field_key(&f);
        if entered.read_clipboard {
            self.services.context.read_clipboard(key.clone());
        }
        match entered.capture {
            Some(ScreenCapture::Take { ticket }) => match area {
                Some(area) => {
                    if !self.hook.clear_preview_for_context() {
                        self.screen.on_result(ticket, String::new(), now);
                        self.emit(RuntimeEvent::ScreenUnavailable { reason: "native draft cleanup is not confirmed".into() });
                        return;
                    }
                    self.screen_field = Some((ticket, key));
                    self.services.context.capture_screen(
                        ticket,
                        &target,
                        area,
                        rule.language.as_deref(),
                    );
                }
                // nowhere to capture around: the field has no screen text
                None => {
                    self.screen.on_result(ticket, String::new(), now);
                }
            },
            Some(ScreenCapture::Reuse { text }) => {
                let fx =
                    self.suggester
                        .on_screen(&f.app, f.domain.as_deref(), f.element, &text, now);
                self.run(fx, now);
            }
            None => {}
        }
    }

    /// The recognized text of a screen capture: it goes into the request of the field it was taken for.
    pub fn on_screen(&mut self, ticket: u64, text: String, now: u64) {
        if let Some(text) = self.screen.on_result(ticket, text, now)
            && let Some((_, key)) = self.screen_field.take_if(|(t, _)| *t == ticket)
        {
            let fx =
                self.suggester
                    .on_screen(&key.app, key.domain.as_deref(), key.element, &text, now);
            self.run(fx, now);
        }
        self.report_recognizing(now);
        self.finish();
    }

    /// The clipboard read for `field`: what of it may go into the request ([`clipboard_context`]) goes there.
    pub fn on_clipboard(&mut self, field: FieldKey, text: &str, flags: ClipboardFlags, now: u64) {
        if !self.sources.clipboard {
            return;
        }
        if let Some(text) = clipboard_context(text, flags) {
            let fx = self.suggester.on_clipboard(
                &field.app,
                field.domain.as_deref(),
                field.element,
                &text,
                now,
            );
            self.clipboard = Some((field, text));
            self.run(fx, now);
        }
        self.finish();
    }

    fn report_recognizing(&mut self, now: u64) {
        let on = self.screen.recognizing(now);
        if on != self.recognizing {
            self.recognizing = on;
            self.emit(RuntimeEvent::Recognizing(on));
        }
    }

    /// Carries out the engine's events that came since the last call.
    pub fn pump_engine(&mut self, now: u64) {
        for event in self.engine.poll() {
            self.on_engine(event, now);
        }
    }

    pub fn on_engine(&mut self, event: Event, now: u64) {
        if let (Some(id), Some(s)) = (event_id(&event), self.rewrite.as_ref())
            && s.running == Some(Running::Local(id))
        {
            self.on_rewrite_engine(event, now);
            return;
        }
        let (id, reply) = match event {
            Event::State(state) => {
                // typo candidates are weighed by the model only while it can answer
                self.suggester.set_model_scoring(matches!(state, writepilot_core::supervisor::EngineState::Ready { .. }));
                self.emit(RuntimeEvent::Engine(EngineStatus::State(state)));
                return;
            }
            Event::Scores { id, logprobs } => {
                let Some(asked) = self.asked.remove(&id) else {
                    return;
                };
                let fx = self.suggester.on_reply(Reply::Scores { ticket: asked.ticket, logprobs }, now);
                self.run(fx, now);
                self.finish();
                return;
            }
            Event::Word { id, text } => (id, Some((text, false))),
            Event::Finished {
                id,
                outcome: Outcome::Done { text },
            } => (id, Some((text, true))),
            Event::Finished {
                id,
                outcome: Outcome::Superseded | Outcome::Cancelled | Outcome::Error(_),
            } => (id, None),
            Event::Alternatives { id, words } => {
                let Some(asked) = self.asked.remove(&id) else {
                    return;
                };
                let fx = self.suggester.on_reply(
                    Reply::Alts {
                        ticket: asked.ticket,
                        words,
                    },
                    now,
                );
                self.run(fx, now);
                self.finish();
                return;
            }
            // Synonyms come whole with the finished request; tokens of a Rewrite at the caret are handled above
            Event::Token { .. } => return,
        };
        let Some(asked) = self.asked.get(&id) else {
            return; // cancelled, or asked for an earlier field or text: stale
        };
        let (ticket, asked_at, was_shown) = (asked.ticket, asked.at, asked.shown);
        let reply = match reply {
            // a word of a suggestion so far; Synonyms are read only when finished
            Some((text, false)) if asked.kind == Kind::Suggestion => Reply::Word { ticket, text },
            Some((_, false)) => return,
            Some((text, true)) => Reply::Done { ticket, text },
            None => Reply::Ended { ticket },
        };
        let suggestion_reply = asked.kind == Kind::Suggestion;
        let ended = !matches!(reply, Reply::Word { .. });
        if ended {
            self.asked.remove(&id);
        }
        let fx = self.suggester.on_reply(reply, now);
        let shows = fx.iter().any(|e| matches!(e, Effect::Show { .. }));
        if suggestion_reply && (ended || !was_shown) {
            self.trace_hint(crate::HintTrace::Reply { shows, ended }, Some(ticket));
        }
        self.run(fx, now);
        // a suggestion the window could not draw did not appear
        if !was_shown && shows && self.shown.is_some() {
            self.pending_shown_event = Some((id, asked_at));
        }
        self.finish();
    }

    pub fn on_timer(&mut self, now: u64) {
        self.now = now;
        self.sync_rewrite_source();
        if self.rewrite_check.as_ref().is_some_and(|p| now >= p.deadline) {
            self.cancel_rewrite_check();
        }
        self.pump_accept(now);
        if self.accept_hold.is_some_and(|t| now >= t) {
            // Release the hold, but never draw the remainder at the pre-insertion caret.
            self.release_accept_hold();
        }
        if self.fading.is_some_and(|t| now >= t) {
            // no new suggestion came in time
            self.fading = None;
            if self.shown.take().is_some() {
                self.view.hide();
                self.hidden(HideReason::TextChanged);
            }
        }
        if let Some(watch) = self.scroll.as_mut().filter(|w| !w.read_asked && now >= w.changed_at + SCROLL_SETTLE_MS) {
            // the caret may have stayed put: a reading tells, and draws the suggestion if so
            watch.read_asked = true;
            self.field.read_now();
        }
        if self.rewrite_due.is_some_and(|t| now >= t) {
            // no reading after the key came in time: the capture reads the field as it is now
            self.start_due_rewrite(now);
        }
        if self.await_tab.as_ref().is_some_and(|w| now >= w.deadline) {
            // a suggestion acknowledged by now still takes the key: publish what is on screen, then decide
            self.now = now;
            self.finish();
            self.give_back_awaited_tab();
        }
        if let Some((key, _)) = self.space_due.take_if(|(_, t)| now >= *t) {
            // no reading after the first Space came in time: an ordinary space
            self.run(vec![Effect::SendKey(key)], now);
            self.hook.release_keys();
        }
        let mut fx = self.suggester.tick(now);
        if let Some(on_battery) = self.power.poll(&mut *self.services.power, now) {
            self.hint_memory.clear();
            self.emit(RuntimeEvent::Battery { on_battery });
            fx.extend(self.suggester.set_on_battery(on_battery, now));
        }
        if self.fullscreen_polled.is_none_or(|t| now >= t + FULLSCREEN_POLL_MS) {
            self.fullscreen_polled = Some(now);
            let fullscreen = self.services.fullscreen.exclusive_fullscreen();
            if fullscreen != self.fullscreen {
                self.fullscreen = fullscreen;
                // keys were not read meanwhile: the field as it is now
                if !fullscreen { self.field.read_now(); }
            }
        }
        self.run(fx, now);
        self.report_recognizing(now);
        // whatever takes keys (a suggestion, the Rewrite window, a fix, emoji, a Labs list) does so only while fresh
        // readings confirm the field
        if self.suggester.wants_fresh_readings() {
            if self.recheck_at.is_none_or(|t| now >= t) {
                self.field.read_now();
                self.recheck_at = Some(now + RECHECK_MS);
            }
        } else {
            self.recheck_at = None;
        }
        self.finish();
    }

    fn run(&mut self, fx: Vec<Effect>, now: u64) {
        self.now = now;
        let mut queue: VecDeque<Effect> = fx.into();
        while let Some(effect) = queue.pop_front() {
            match effect {
                Effect::Request {
                    ticket,
                    prompt,
                    max_words,
                } => {
                    let id = self
                        .engine
                        .suggest(&prompt.stable, &prompt.typed, max_words);
                    self.trace_hint(crate::HintTrace::Request, Some(ticket));
                    self.ask(id, ticket, Kind::Suggestion, now);
                }
                Effect::RequestAlts {
                    ticket,
                    stable,
                    typed,
                    count,
                } => {
                    let id = self.engine.alts(&stable, &typed, count);
                    self.ask(id, ticket, Kind::Alternatives, now);
                }
                Effect::RequestScore {
                    ticket,
                    stable,
                    typed,
                    words,
                } => {
                    let id = self.engine.score(&stable, &typed, &words);
                    self.ask(id, ticket, Kind::Score, now);
                }
                Effect::RequestSynonyms { ticket, request } => {
                    let id = self.engine.rewrite(
                        &request.instruction,
                        &request.text,
                        request.max_tokens,
                    );
                    self.ask(id, ticket, Kind::Synonyms, now);
                }
                Effect::Cancel { ticket } => {
                    if self.asked.values().any(|a| a.ticket == ticket && a.kind == Kind::Suggestion) {
                        self.trace_hint(crate::HintTrace::Cancel, Some(ticket));
                    }
                    let ids: Vec<u64> = self
                        .asked
                        .iter()
                        .filter(|(_, a)| a.ticket == ticket)
                        .map(|(id, _)| *id)
                        .collect();
                    for id in ids {
                        self.asked.remove(&id);
                        self.engine.cancel(id);
                    }
                }
                // the rest after accepted text waits for the text to land
                Effect::Show { text } if self.accept_hold.is_some() || self.accept_geometry.is_some() || self.pending_accept.is_some() || self.probing_remainder() => {
                    self.trace_skip("acceptance_pending");
                    self.held_show = Some(text);
                }
                Effect::Show { text } => self.show(text),
                Effect::Hide(why) => {
                    self.trace_hint(crate::HintTrace::Hidden(why), None);
                    self.hook.hide_preview(why);
                    self.hint_preparation_pending = false;
                    self.accept_hold = None;
                    self.accept_geometry = None;
                    if let Some(probe) = self.confirmed_remainder.as_ref().and_then(|r| r.probe.as_ref()) {
                        probe.cancel();
                    }
                    self.held_show = None;
                    self.wheel_while_accepting = false;
                    self.pending_shown_event = None;
                    if let Some((receipt, _)) = self.presentations[0].take() { receipt.revoke(); }
                    if why == HideReason::TextChanged && self.shown.is_some() && !self.hint_suspended() && self.fix.is_none() {
                        if self.fading.is_none() {
                            self.fading = Some(now + FADE_MS);
                        }
                        self.suggester.set_suggestion_drawn(true);
                        continue;
                    }
                    self.fading = None;
                    if self.shown.take().is_some() {
                        self.hidden(why);
                    }
                    if why == HideReason::EmptyField {
                        self.view.hide_at_once();
                    } else {
                        self.view.hide();
                    }
                    self.suggester.set_suggestion_drawn(true);
                }
                Effect::Insert { text } => {
                    let Some((target, lease)) = self.reading.as_ref().map(|r| r.target.clone()).zip(self.keys_held_for_accept) else {
                        queue.clear();
                        queue.extend(self.suggester.on_insert_failed(false));
                        continue;
                    };
                    self.next_accept_id += 1;
                    let clearance = self.view.clear_for_input();
                    if let Some((receipt, _)) = self.presentations[0].take() { receipt.revoke(); }
                    let field = &self.reading.as_ref().unwrap().field;
                    let request = AcceptRequest { id: self.next_accept_id, target, text, before: field.before.clone(), after: field.after.clone(), lease, cancellation: AcceptCancellation::default(), clearance };
                    self.pending_accept = Some(PendingAcceptance { request: request.clone(), effects: queue.drain(..).collect(), reading: None });
                    self.emit(RuntimeEvent::AcceptanceStarted { id: request.id, at_ms: now, deadline_ms: lease.deadline_ms });
                    self.hook.start_accept(request);
                }
                Effect::SendKey(chord) => {
                    if self.keys_held_for_accept.is_some() {
                        self.accept_replay = true;
                        continue;
                    }
                    let result = match self.reading.as_ref() {
                        Some(r) => self.hook.send_chord(chord, &r.target),
                        None => Err(InputError::TargetChanged("no field has been read")),
                    };
                    if let Err(error) = result {
                        self.emit(RuntimeEvent::InputFailed {
                            action: InputAction::SendKey,
                            error,
                        });
                    }
                }
                Effect::StartRewrite => {
                    if self.key_at.is_some() {
                        // the field has not shown that key yet (Edge applies Ctrl+A after the hook passed it): the
                        // capture would see the text as it was before it
                        self.rewrite_due = Some(now + REWRITE_SETTLE_MS);
                        self.field.read_now();
                    } else {
                        let fx = self.start_rewrite(now);
                        queue.extend(fx);
                    }
                }
                Effect::AcceptRewrite => {
                    // the window hears of the `Enter` before the replacement's outcome
                    if self.rewrite.is_some() {
                        self.emit(RuntimeEvent::RewriteKey(writepilot_core::rewrite_view::WindowKey::Accept));
                    }
                    let fx = self.accept_rewrite(now);
                    queue.extend(fx);
                }
                Effect::RewriteKey(key) => self.rewrite_key(key),
                Effect::CancelRewrite => {
                    self.rewrite_due = None;
                    let fx = self.cancel_rewrite(now);
                    queue.extend(fx);
                }
                Effect::ShowFix { typed, fix } => self.draw_fix(typed, fix),
                Effect::HideFix => {
                    self.fix = None;
                    self.view.hide_fix();
                    self.suggester.set_fix_drawn(true);
                }
                Effect::ShowList(list) => self.draw_list(list),
                Effect::HideList => {
                    self.list = None;
                    self.view.hide_list();
                    self.suggester.set_list_drawn(true);
                }
                Effect::Replace { delete, after, text } => {
                    if let Err(error) = self.replace(delete, after, &text, now) {
                        self.input_failed(InputAction::Replace, error, &mut queue);
                    }
                }
                Effect::ReplaceSelection { text } => {
                    // typed text takes the place of the selection in the field
                    if let Err(error) = self.replace(0, 0, &text, now) {
                        self.input_failed(InputAction::Replace, error, &mut queue);
                    }
                }
                Effect::Completed { text } => {
                    if let Some(r) = self.reading.as_ref() {
                        let field = r.field.clone();
                        let sample = self.recorder.on_accepted(&field, self.suggester.settings());
                        self.record(sample);
                        let completed = stats::words(&text);
                        self.count_words(
                            &field.app,
                            field.domain.as_deref(),
                            Count {
                                completed,
                                rewritten: 0,
                            },
                        );
                        self.emit(RuntimeEvent::Completed {
                            at_ms: now,
                            exe: field.app,
                            domain: field.domain,
                            text,
                        });
                    }
                }
            }
        }
    }

    /// `Ctrl+D`: the text is captured and the window opens with it; nothing is asked of the model until the user chooses
    /// an action in the window ([`Orchestrator::rewrite_action`]). Returns what the
    /// logic does when no Rewrite could start.
    fn start_rewrite(&mut self, now: u64) -> Vec<Effect> {
        // A newer `Ctrl+D` replaces the open session. When no new session starts, the window of the dropped one is
        // told to close; a new `RewriteStarted` replaces it in place.
        let dropped = self.drop_rewrite();
        let Some(r) = self.reading.clone() else {
            self.close_window_of(dropped);
            return self.suggester.rewrite_finished(now);
        };
        let capture = match self.hook.rewrite_capture(&r.target) {
            Ok(c) => c,
            Err(refusal) => {
                self.close_window_of(dropped);
                self.emit(RuntimeEvent::RewriteFailed {
                    reason: refusal.to_string(),
                });
                return self.suggester.rewrite_finished(now);
            }
        };
        // The provider can block past the hook's independent deadline. A late
        // capture must never open Rewrite after the shortcut lease was released.
        if let Some(pending) = self.rewrite_check.as_ref() {
            if !self.hook.claim_rewrite_shortcut(&r.target, pending.lease) {
                self.restore_rewrite_caret(&capture);
                self.close_window_of(dropped);
                return self.suggester.rewrite_finished(now);
            }
        }
        let ctx = self.rewrite_context(&r.field);
        let session = Session::new(capture, r.field.app.clone(), r.field.domain.clone(), ctx);
        let g = &r.geometry;
        let word_selected = r.field.has_selection && r.field.selected == session.capture.selected
            && writepilot_core::spelling::complete_selection(&session.capture.selected, &session.capture.before, &session.capture.after).is_some();
        let rule = self.suggester.settings().rule(&r.field.app, r.field.domain.as_deref());
        // Only script evidence is used, so a bounded suffix may be visited in reverse.
        let nearby: String = session.capture.before.chars().rev().take(256)
            .chain(session.capture.after.chars().take(256)).collect();
        self.emit(RuntimeEvent::RewriteStarted {
            session_id: session.id,
            text: session.capture.selected.clone(),
            word_selected,
            spelling_language: if word_selected { writepilot_core::spelling::guess_language(&session.capture.selected, &nearby, rule.language.as_deref()) } else { Default::default() },
            caret: g.caret.map(rect),
            field: g.element.map(rect),
            dpi: g.dpi.unwrap_or(DEFAULT_DPI),
        });
        // A text no action can rewrite (too long) is told at once, not after the user chose one.
        let check = session.request(&Action::Improve).map(|_| ());
        self.rewrite = Some(session);
        self.sync_rewrite_source();
        match check {
            Ok(()) => Vec::new(),
            Err(reason) => self.rewrite_failed(reason, now),
        }
    }

    /// What a Rewrite in `field` takes into account besides the text.
    fn rewrite_context(&self, field: &Field) -> RewriteContext {
        let st = self.suggester.settings();
        let rule = st.rule(&field.app, field.domain.as_deref());
        let key = field_key(field);
        RewriteContext {
            spellcheck_words: self.suggester.spellcheck_words().clone(),
            tone: self.rewrite_tone,
            length: self.rewrite_length,
            instructions: st.instructions.clone(),
            app_instructions: rule.instructions,
            language: rule
                .language
                .as_deref()
                .map(language_name)
                .unwrap_or_default(),
            profile: self.profile_for(field),
            screen: self.screen.current().to_string(),
            clipboard: self
                .clipboard
                .as_ref()
                .filter(|(k, _)| *k == key)
                .map(|(_, t)| t.clone())
                .unwrap_or_default(),
        }
    }

    /// The writing profile a Rewrite in `field` takes: none unless «Use the writing profile in Rewrite» is on.
    /// The suggestions build their profile elsewhere and do not depend on the switch.
    fn profile_for(&self, field: &Field) -> String {
        if !self.suggester.settings().rewrite_profile {
            return String::new();
        }
        personal::profile::build(
            &self.writing,
            &personal::scope(&field.app, field.domain.as_deref()),
            self.suggester.settings().personalize,
        )
    }

    /// Asks for the variant of `action`: from the cloud provider when cloud Rewrite is on and admitted,
    /// otherwise from the local engine; a request under way is cancelled first. Nothing changes when the request
    /// cannot be made.
    fn ask_rewrite(&mut self, action: Action) -> Result<(), String> {
        self.ask_rewrite_owned(action, None)
    }

    fn ask_rewrite_owned(&mut self, action: Action, ownership: Option<crate::RewriteOwnership>) -> Result<(), String> {
        let Some(s) = self.rewrite.as_mut() else {
            return Err("no Rewrite is open".into());
        };
        let req = s.request(&action)?;
        let protected_forms = writepilot_core::rewrite::protected_spelling_forms(&s.capture.selected, &action, &s.ctx.spellcheck_words);
        let identity = !protected_forms.is_empty()
            && writepilot_core::spelling::selected_term(&s.capture.selected).is_some();
        match s.running.take() {
            Some(Running::Local(id)) => self.engine.cancel(id),
            Some(Running::Cloud(id)) => self.services.cloud.cancel(id),
            None => {}
        }
        s.running = if identity { None } else { Some(if cloud::admit(&self.cloud).is_ok() {
            self.next_cloud_id += 1;
            self.services
                .cloud
                .start(self.next_cloud_id, &self.cloud, &req);
            Running::Cloud(self.next_cloud_id)
        } else {
            // the local bound follows the length of the text, the cloud keeps its own
            Running::Local(
                self.engine
                    .rewrite(&req.instruction, &req.text, req.local_max_tokens),
            )
        }) };
        s.action = action;
        s.protected_forms = protected_forms;
        s.reply = RewriteReply::for_action(&s.capture.selected, &s.action);
        s.variant.clear();
        s.done = false;
        s.accept_pending = false;
        s.refused = false;
        s.revision = ownership.as_ref().map_or_else(crate::next_rewrite_revision, |owner| owner.revision);
        s.ownership = ownership;
        let (session_id, revision) = (s.id, s.revision);
        self.emit(RuntimeEvent::RewriteRestarted { session_id, revision });
        if identity {
            let s = self.rewrite.as_mut().expect("the current Rewrite session");
            let text = s.capture.selected.clone();
            s.variant = text.clone();
            s.done = true;
            self.emit(RuntimeEvent::RewriteToken { text: text.clone() });
            self.emit(RuntimeEvent::RewriteDone { text });
        }
        Ok(())
    }

    fn on_rewrite_engine(&mut self, event: Event, now: u64) {
        let fx = match event {
            Event::Token { text, .. } => self.rewrite_part(text, now),
            Event::Finished { outcome, .. } => match outcome {
                Outcome::Done { text } => self.rewrite_done(Some(text), now),
                Outcome::Error(reason) => self.rewrite_failed(reason, now),
                Outcome::Superseded | Outcome::Cancelled => {
                    self.rewrite_failed("the engine dropped the request".into(), now)
                }
            },
            Event::State(_) | Event::Word { .. } | Event::Alternatives { .. } | Event::Scores { .. } => Vec::new(),
        };
        self.run(fx, now);
        self.finish();
    }

    /// A reply of a cloud Rewrite; replies of a request no longer running are dropped.
    pub fn on_cloud(&mut self, id: u64, reply: CloudReply, now: u64) {
        if self.rewrite.as_ref().and_then(|s| s.running) != Some(Running::Cloud(id)) {
            return;
        }
        let fx = match reply {
            CloudReply::Part(text) => self.rewrite_part(text, now),
            CloudReply::Done(text) => self.rewrite_done(Some(text), now),
            CloudReply::Failed(reason) => self.rewrite_failed(reason, now),
        };
        self.run(fx, now);
        self.finish();
    }

    /// A piece of the model's reply: its clean part goes to the window. When a second variant starts, the request
    /// is stopped and the first variant is complete.
    fn rewrite_part(&mut self, text: String, now: u64) -> Vec<Effect> {
        let Some(s) = self.rewrite.as_mut() else {
            return Vec::new();
        };
        let piece = s.reply.push(&text);
        s.variant = s.reply.text().to_string();
        if !piece.text.is_empty() && s.protected_forms.is_empty() {
            self.emit(RuntimeEvent::RewriteToken { text: piece.text });
        }
        if !piece.complete {
            return Vec::new();
        }
        // its later events no longer match the running request and are dropped
        match self.rewrite.as_mut().and_then(|s| s.running.take()) {
            Some(Running::Local(id)) => self.engine.cancel(id),
            Some(Running::Cloud(id)) => self.services.cloud.cancel(id),
            None => {}
        }
        self.rewrite_done(None, now)
    }

    /// The variant is complete: `whole` is the whole reply when the model ended it, `None` when it was stopped.
    fn rewrite_done(&mut self, whole: Option<String>, now: u64) -> Vec<Effect> {
        let Some(s) = self.rewrite.as_mut() else {
            return Vec::new();
        };
        s.running = None;
        let rest = s.reply.finish(whole.as_deref()).text;
        let text = s.reply.text().to_string();
        if !writepilot_core::spelling::preserves_forms(&s.protected_forms, &text) {
            s.variant.clear();
            s.done = false;
            return self.rewrite_failed("spelling_dictionary_changed".into(), now);
        }
        let rest = if s.protected_forms.is_empty() { rest } else { text.clone() };
        s.variant = text.clone();
        s.done = true;
        if !rest.is_empty() {
            self.emit(RuntimeEvent::RewriteToken { text: rest });
        }
        let Some(s) = self.rewrite.as_mut() else {
            return Vec::new();
        };
        let accept = s.accept_pending && s.ownership.as_ref().is_none_or(|owner| owner.active.load(std::sync::atomic::Ordering::Acquire));
        self.emit(RuntimeEvent::RewriteDone { text });
        if accept {
            self.accept_rewrite(now)
        } else {
            Vec::new()
        }
    }

    /// No variant comes: the window shows why. While it is open it keeps its keys, so `Enter` does not reach the
    /// application; `Enter` and `Tab` do nothing then, `Esc` closes the window.
    fn rewrite_failed(&mut self, reason: String, _now: u64) -> Vec<Effect> {
        if let Some(s) = self.rewrite.as_mut() {
            s.running = None;
            s.accept_pending = false;
        }
        self.emit(RuntimeEvent::RewriteFailed { reason });
        Vec::new()
    }

    /// A quick action or the user's own instruction in the Rewrite window: a new variant replaces the one shown.
    pub fn rewrite_action(&mut self, action: Action, now: u64) {
        self.rewrite_action_with_skills(action, writepilot_core::rewrite::Skills::default(), false, None, now);
    }

    pub fn rewrite_action_with_skills(&mut self, action: Action, skills: writepilot_core::rewrite::Skills, auto_apply: bool, ownership: Option<crate::RewriteOwnership>, _now: u64) {
        let owned = self.rewrite.as_ref().is_some_and(|s| match ownership.as_ref() {
            Some(owner) => owner.session_id == s.id && owner.revision > s.revision
                && owner.active.load(std::sync::atomic::Ordering::Acquire),
            None => !auto_apply,
        });
        if !owned { return; }
        let req = self.rewrite.as_ref().map(|s| s.request_with_skills(&action, &skills));
        match req {
            Some(Ok(_)) => {
                if let Some(s) = self.rewrite.as_mut() { s.skills = skills; }
                if let Err(reason) = self.ask_rewrite_owned(action, ownership) {
                    self.emit(RuntimeEvent::RewriteFailed { reason });
                } else if let Some(s) = self.rewrite.as_mut() {
                    s.accept_pending = auto_apply;
                }
            }
            Some(Err(reason)) => {
                if let (Some(owner), Some(s)) = (ownership, self.rewrite.as_mut()) {
                    let running = s.running.take();
                    s.accept_pending = false;
                    s.done = false;
                    s.refused = true;
                    s.variant.clear();
                    s.revision = owner.revision;
                    s.ownership = Some(owner);
                    let (session_id, revision) = (s.id, s.revision);
                    match running {
                        Some(Running::Local(id)) => self.engine.cancel(id),
                        Some(Running::Cloud(id)) => self.services.cloud.cancel(id),
                        None => {}
                    }
                    self.emit(RuntimeEvent::RewriteRestarted { session_id, revision });
                }
                self.emit(RuntimeEvent::RewriteFailed { reason });
            }
            None => {}
        }
    }

    /// `Enter` in the Rewrite window: the variant replaces the source text, checked and confirmed;
    /// while the variant is still coming, as soon as it is complete. A refusal leaves the variant for copying.
    /// UI commands retain the session/action identity through the runtime queue.
    pub fn rewrite_accept_for(&mut self, session: u64, revision: u64, now: u64) {
        if self.rewrite.as_ref().is_some_and(|s| s.id == session && s.revision == revision) {
            self.rewrite_accept(now);
        }
    }
    // A validated close dismisses its capture even if a settings/profile refresh
    // advanced the runtime revision before this queued message arrived.
    // A window whose session the loop no longer holds is told to close all the same, so it never stays open.
    pub fn rewrite_cancel_for(&mut self, session: u64, now: u64) {
        if self.rewrite.as_ref().is_some_and(|s| s.id == session) {
            self.rewrite_cancel(now);
        } else {
            self.emit(RuntimeEvent::RewriteClosed { session_id: session });
        }
    }

    pub fn rewrite_accept(&mut self, now: u64) {
        let fx = self.accept_rewrite(now);
        self.run(fx, now);
        self.finish();
    }

    fn accept_rewrite(&mut self, now: u64) -> Vec<Effect> {
        let Some(s) = self.rewrite.as_mut() else {
            return Vec::new();
        };
        if s.refused {
            // the window shows the refusal: the key stays out of the application and does not try again
            return Vec::new();
        }
        if !s.done {
            s.accept_pending = s.running.is_some();
            return Vec::new();
        }
        if s.variant.trim().is_empty() {
            return Vec::new();
        }
        let variant = s.variant.clone();
        let outcome = self.hook.rewrite_replace(&s.capture, &variant);
        let refused = |reason: String, kind: RewriteRefusal, partial: Option<String>| {
            RuntimeEvent::RewriteRefused {
                reason,
                kind,
                variant: variant.clone(),
                partial,
            }
        };
        let event = match outcome {
            ReplaceOutcome::Replaced(_) | ReplaceOutcome::NotConfirmed(Confirmation::Replaced) => {
                let (app, domain) = (s.app.clone(), s.domain.clone());
                self.rewrite = None;
                self.count_words(
                    &app,
                    domain.as_deref(),
                    Count {
                        completed: 0,
                        rewritten: stats::words(&variant),
                    },
                );
                self.emit(RuntimeEvent::RewriteReplaced {
                    text: variant.clone(),
                });
                self.field.read_after_key();
                return self.suggester.rewrite_finished(now);
            }
            ReplaceOutcome::Refused(r) => refused(r.to_string(), refusal_kind(&r), None),
            ReplaceOutcome::NotConfirmed(Confirmation::PartiallyReplaced { inserted, .. }) => {
                refused(
                    "the text was replaced only in part".into(),
                    RewriteRefusal::Partial,
                    Some(inserted),
                )
            }
            ReplaceOutcome::NotConfirmed(Confirmation::NotReplaced { reason, variant_left_in_clipboard }) => {
                let kind = if variant_left_in_clipboard { RewriteRefusal::InClipboard } else { RewriteRefusal::InputFailed };
                refused(reason, kind, None)
            }
        };
        s.accept_pending = false;
        s.refused = true;
        self.emit(event);
        // the variant stays in the window for copying; while the window is open its keys stay its own, so `Enter`
        // does not reach the application: `Esc` or closing the window ends it
        Vec::new()
    }

    /// `Esc` in the Rewrite window, or the window closed: the source text stays as it is.
    pub fn rewrite_cancel(&mut self, now: u64) {
        let fx = self.cancel_rewrite(now);
        self.run(fx, now);
        self.finish();
    }

    fn cancel_rewrite(&mut self, now: u64) -> Vec<Effect> {
        if self.rewrite.is_none() {
            return Vec::new();
        }
        self.drop_rewrite();
        self.emit(RuntimeEvent::RewriteCancelled);
        self.suggester.rewrite_finished(now)
    }

    /// A key the hook caught for the open Rewrite window: the window acts on it; a digit carries the
    /// action it starts, `1` translating the captured text into the other language of the pair.
    fn rewrite_key(&mut self, key: writepilot_core::suggest::RewriteWindowKey) {
        use writepilot_core::rewrite_view::WindowKey;
        use writepilot_core::suggest::RewriteWindowKey as K;
        let Some(s) = self.rewrite.as_ref() else { return };
        let key = match key {
            K::Next => WindowKey::Next,
            K::Previous => WindowKey::Previous,
            K::Escape => WindowKey::Escape,
            K::Digit(n) => match writepilot_core::rewrite::quick_action(n, &s.capture.selected) {
                Some(action) => WindowKey::Run(action),
                None => return,
            },
        };
        self.emit(RuntimeEvent::RewriteKey(key));
    }

    /// The window's instruction field took or gave back the focus.
    pub fn rewrite_window_focus_for(&mut self, session: u64, focused: bool) {
        if self.rewrite.as_ref().is_some_and(|s| s.id == session) { self.rewrite_window_focus(focused); }
    }

    pub fn rewrite_window_focus(&mut self, focused: bool) {
        self.suggester.set_rewrite_window_focus(focused);
        self.sync_rewrite_source();
        if !focused { self.field.read_now(); }
        self.finish();
    }

    /// The hook keeps `Enter` and `Esc` (and, until the user types there, `Tab` and the digits `1`-`3`)
    /// for the open Rewrite in the window it was started in, as long as the session lives and its instruction field
    /// does not have the focus.
    fn sync_rewrite_source(&mut self) {
        let source = self.rewrite.as_ref().filter(|_| !self.suggester.rewrite_window_focused()).map(|s| {
            writepilot_core::keys::RewriteSource { foreground: s.capture.target.foreground, pid: s.capture.target.pid }
        });
        if source != self.rewrite_source {
            self.rewrite_source = source;
            self.hook.set_rewrite_source(source);
        }
    }

    /// Ends the open session, if any, and gives back its id.
    fn drop_rewrite(&mut self) -> Option<u64> {
        let session = self.rewrite.take()?;
        self.sync_rewrite_source();
        match session.running {
            Some(Running::Local(id)) => self.engine.cancel(id),
            Some(Running::Cloud(id)) => self.services.cloud.cancel(id),
            None => {}
        }
        self.restore_rewrite_caret(&session.capture);
        Some(session.id)
    }

    /// A session dropped without `Esc` (the loop stops): its window closes.
    fn close_dropped_rewrite(&mut self) {
        let dropped = self.drop_rewrite();
        self.close_window_of(dropped);
    }

    fn close_window_of(&self, dropped: Option<u64>) {
        if let Some(session_id) = dropped {
            self.emit(RuntimeEvent::RewriteClosed { session_id });
        }
    }

    fn restore_rewrite_caret(&mut self, capture: &Capture) {
        if capture.original_caret_utf16.is_some() {
            self.hook.rewrite_restore_caret(capture);
            self.field.read_after_key();
        }
    }

    /// Stored texts changed by a deletion: a Rewrite request made with the old profile is asked again without it.
    fn refresh_rewrite_profile(&mut self) {
        let Some((app, domain)) = self
            .rewrite
            .as_ref()
            .map(|s| (s.app.clone(), s.domain.clone()))
        else {
            return;
        };
        let field = Field {
            app,
            domain,
            ..Field::default()
        };
        let profile = self.profile_for(&field);
        let Some(s) = self.rewrite.as_mut() else {
            return;
        };
        if s.ctx.profile == profile {
            return;
        }
        s.ctx.profile = profile;
        if s.running.is_some() {
            let action = s.action.clone();
            if let Err(reason) = self.ask_rewrite(action) {
                self.emit(RuntimeEvent::RewriteFailed { reason });
            }
        }
    }

    /// A finished visit gives a text to store: it is recorded and the profile's texts read again.
    fn record(&mut self, sample: Option<Sample>) {
        let (Some(sample), Some(store)) = (sample, self.services.store.as_mut()) else {
            return;
        };
        let at = (self.services.unix_ms)().div_euclid(1000);
        match store.add(&sample, at) {
            Ok(()) => self.reload_writing(),
            Err(e) => self.emit(RuntimeEvent::Store(StoreStatus::Failed(e))),
        }
    }

    fn reload_writing(&mut self) {
        let Some(store) = self.services.store.as_mut() else {
            return;
        };
        match store.texts() {
            Ok((texts, generation)) => {
                self.writing = texts.clone();
                self.suggester.set_writing(texts, generation);
            }
            Err(e) => self.emit(RuntimeEvent::Store(StoreStatus::Failed(e))),
        }
    }

    fn count_words(&mut self, exe: &str, domain: Option<&str>, count: Count) {
        if count.completed == 0 && count.rewritten == 0 {
            return;
        }
        let Some(store) = self.services.store.as_mut() else {
            return;
        };
        let day = Day::local((self.services.unix_ms)(), self.utc_offset_min);
        if let Err(e) = store.add_stats(day, &stats::place_key(exe, domain), count) {
            self.emit(RuntimeEvent::Store(StoreStatus::Failed(e)));
        }
    }

    pub fn saved_counts(&mut self) -> Result<Vec<(String, u64)>, String> {
        match self.services.store.as_mut() {
            Some(store) => store.counts(),
            None => Ok(Vec::new()),
        }
    }

    /// «Delete All…» or one app or site: the texts go, the visit under way records nothing, the profile is rebuilt at
    /// once and requests made with the old one are cancelled.
    pub fn delete_saved(&mut self, what: Deletion, now: u64) -> Result<(), String> {
        self.hint_memory.clear();
        if self.services.store.is_none() {
            return Err("no data directory: nothing is saved".into());
        }
        // A store can delete its files successfully and then fail while retaining
        // statistics or reloading the profile. Withdraw old excerpts/requests and
        // the current recording visit before that irreversible boundary.
        self.recorder.forget();
        self.writing.clear();
        let fx = self.suggester.forget_writing(now);
        self.run(fx, now);
        self.refresh_rewrite_profile();
        self.finish();
        let store = self.services.store.as_mut().expect("store checked above");
        let deleted = match what {
            Deletion::All => store.delete_all(),
            Deletion::Scope(scope) => store.delete_scope(&scope).map(|_| ()),
        };
        let status = store.status();
        self.emit(RuntimeEvent::Store(status));
        deleted?;
        let Some(store) = self.services.store.as_mut() else { return Ok(()); };
        let (texts, generation) = store.texts()?;
        self.writing = texts.clone();
        let fx = self.suggester.delete_writing(texts, generation, now);
        self.run(fx, now);
        self.refresh_rewrite_profile();
        self.finish();
        Ok(())
    }

    /// Completed and rewritten words of `from..=to`, by day, by app or site, and in all.
    pub fn statistics(&mut self, from: Day, to: Day) -> Result<Statistics, String> {
        let Some(store) = self.services.store.as_mut() else {
            return Ok(Statistics::default());
        };
        let mut counts = MemoryStats::new();
        for (day, place, count) in store.stats(from, to)? {
            counts.add(day, &place, count);
        }
        Ok(Statistics {
            by_day: counts.by_day(from, to),
            by_place: counts.by_place(from, to),
            total: counts.total(from, to),
        })
    }

    fn ask(&mut self, id: u64, ticket: u64, kind: Kind, now: u64) {
        self.asked.insert(
            id,
            Asked {
                ticket,
                kind,
                at: now,
                shown: false,
            },
        );
    }

    /// The field's text may have changed at `at_ms`: a key the user typed went to it, or WritePilot typed text into it
    /// itself. Until the field is read after that, nothing is drawn from the caret of the last reading ([`Self::put`]);
    /// the hint on screen is readied for the new text, or hidden at once where it cannot be.
    fn expect_edit(&mut self, at_ms: u64) {
        self.possible_edit_at = Some(self.possible_edit_at.map_or(at_ms, |t| t.max(at_ms)));
        if self.shown.is_some() && self.fix.is_none() && self.list.is_none() && !self.hint_in_host {
            let safe = self.view.prepare_hint_input();
            if let Some((receipt, _)) = self.presentations[0].take() { receipt.revoke(); }
            self.hint_preparation_pending = false;
            self.pending_shown_event = None;
            self.hint_awaits_read = true;
            self.suggester.set_suggestion_drawn(false);
            if !safe {
                self.view.hide_at_once();
                self.shown = None;
                self.fading = None;
                self.hidden(HideReason::TextChanged);
            }
        }
    }

    /// Deletes `after` characters after the caret (`Delete`, the rest of a misspelled word) and `delete`
    /// before it (`Backspace`), then types `text`. The text WritePilot typed is an edit of the field like a key the user
    /// typed: what follows waits for the reading after it (a click on the strip types its word this way).
    fn replace(&mut self, delete: usize, after: usize, text: &str, now: u64) -> Result<(), InputError> {
        let Some(target) = self.reading.as_ref().map(|r| r.target.clone()) else {
            return Err(InputError::TargetChanged("no field has been read"));
        };
        for _ in 0..after {
            self.hook
                .send_chord(Chord::new(SCAN_DELETE, NO_MODS), &target)?;
        }
        for _ in 0..delete {
            self.hook
                .send_chord(Chord::new(SCAN_BACKSPACE, NO_MODS), &target)?;
        }
        self.hook.insert_text(text, &target)?;
        self.expect_edit(now);
        self.field.read_after_key();
        Ok(())
    }

    /// Input was refused: what follows in this batch assumed it went in, so the field state is read again.
    fn input_failed(
        &mut self,
        action: InputAction,
        error: InputError,
        queue: &mut VecDeque<Effect>,
    ) {
        self.emit(RuntimeEvent::InputFailed { action, error });
        queue.clear();
        queue.extend(self.suggester.on_focus_lost());
        self.field.read_now();
    }

    fn show(&mut self, text: String) {
        let choice = self.font_choice();
        let Some(r) = self.reading.as_ref() else {
            return;
        };
        let frame = frame(text, r, &choice);
        self.put(frame);
    }

    /// The user's font for the field's app or site and the font of its editor's settings. The
    /// settings file is read on entering a field of the app and again when its modification time changes.
    fn font_choice(&mut self) -> FontChoice {
        let screen = self.positioning.unwrap_or(self.sources.screen);
        let Some(r) = self.reading.as_ref() else {
            return FontChoice { screen, ..FontChoice::default() };
        };
        let user = self.suggester.settings().rule(&r.field.app, r.field.domain.as_deref()).font;
        let Some(kind) = crate::editor_fonts::kind_of(&r.field.app) else {
            self.editor_font = None;
            return FontChoice { user, editor: None, screen };
        };
        let key = (r.field.app.clone(), r.field.element);
        if self.editor_font.as_ref().is_none_or(|c| c.field != key) {
            let paths = editor_settings_paths(kind);
            let stamp = crate::editor_fonts::stamp(&paths);
            let reuse = self.editor_font.take().filter(|c| c.stamp.is_some() && c.stamp == stamp);
            let font = match reuse {
                Some(c) => c.font,
                None => crate::editor_fonts::read(kind, &paths),
            };
            self.editor_font = Some(EditorFontCache { field: key, stamp, font });
        }
        FontChoice { user, editor: self.editor_font.as_ref().map(|c| c.font.clone()), screen }
    }

    fn trace_skip(&mut self, reason: &'static str) {
        self.trace_hint(crate::HintTrace::Skipped(reason), self.suggester.shown_offer().map(|s| s.0));
    }

    /// Draws `frame` if the window has a place for it. A suggestion it cannot draw (the field tells neither its caret
    /// nor its own rectangle) is not offered to the keys: `Tab` would type text the user never saw; the diagnostics
    /// screen names the reason.
    fn put(&mut self, frame: SuggestionFrame) {
        if self.hint_awaits_read && self.possible_edit_at.is_some() {
            self.trace_skip("awaiting_read");
            self.suggester.set_suggestion_drawn(false);
            return;
        }
        self.hint_preparation_pending = false;
        // while the field's window moves or its text scrolls nothing is drawn; the next steady reading draws it
        //
        let drawn = !self.hint_suspended() && self.view.can_show(&frame);
        // a fading suggestion is replaced in place: for the log it lasts from the new one on
        let replaces_fading = self.fading.take().is_some();
        let lineage = std::mem::take(&mut self.hint_lineage);
        if drawn {
            // A word the model added to the frame on screen continues its receipt's lineage: the words already shown and
            // acknowledged stay acceptable while the new tail is drawn. The same reply from the same offset, the same
            // field and place, the receipt still the current one, nothing hidden in between.
            let anchor = self.suggester.shown_offer().filter(|(_, _, rest)| *rest == frame.text).map(|(lineage, start, _)| (lineage, start));
            let continuing = anchor.is_some() && lineage.as_ref().is_some_and(|previous| Some(previous.anchor) == anchor
                && continues_in_place(&previous.frame, &frame)
                && self.presentations[0].as_ref().is_some_and(|(receipt, target)| receipt.generation == previous.generation
                    && receipt.kind == PresentationKind::Hint
                    && self.reading.as_ref().is_some_and(|r| r.target == *target)));
            // Screen recognition is optional context. A real host draft cannot be
            // excluded from the host's screenshot, so this mode uses the overlay.
            let blocked = self.reading.as_ref().is_some_and(|r| self.hook.preview_blocks_presentation(r));
            let native = if self.sources.screen || self.positioning.unwrap_or(self.sources.screen) || blocked { None } else { self.reading.as_ref().and_then(|r| self.hook.show_preview(r, &frame.text)) };
            self.hint_in_host = native.is_some();
            if let Some(receipt) = native {
                self.view.hide();
                self.view.native_preview(&frame, &receipt);
                if let Some((old, _)) = self.presentations[0].take() {
                    if old.generation != receipt.generation { old.revoke(); }
                }
                self.presentations[0] = self.reading.as_ref().map(|r| (receipt, r.target.clone()));
            } else {
                let reservable = self.reading.as_ref().is_some_and(|r| self.hook.reservation_supported(r));
                let preparation = if blocked { crate::PreviewPreparation::Pending } else if reservable {
                    match self.view.prepare_wrap(&frame) {
                        crate::PreviewPreparation::Ready { additional_lines } => {
                            let clearance = self.hook.needs_reservation_clearance(self.reading.as_ref().unwrap(), additional_lines)
                                .then(|| self.view.clear_for_input()).flatten();
                            self.hook.reserve_preview(self.reading.as_ref().unwrap(), additional_lines, clearance)
                        }
                        state => state,
                    }
                } else { crate::PreviewPreparation::Unavailable };
                match preparation {
                    crate::PreviewPreparation::Pending => {
                        self.trace_skip("preparing_geometry");
                        self.hint_preparation_pending = true;
                        if let Some((old, _)) = self.presentations[0].take() { old.revoke(); }
                        // A stream can retain the preceding picture at the same native position.
                        // Moved source text must never be painted through an obsolete picture.
                        let same_place = !blocked && self.shown.as_ref().is_some_and(|old| old.origin == frame.origin
                            && old.caret == frame.caret && old.field == frame.field && old.line_before == frame.line_before);
                        if !same_place { self.view.hide_at_once(); }
                    }
                    crate::PreviewPreparation::Ready { .. } => self.show_hint(&frame, anchor, continuing),
                    crate::PreviewPreparation::Unavailable => {
                        self.hook.clear_preview();
                        self.show_hint(&frame, anchor, continuing);
                    }
                }
            }
            let text = frame.text.clone();
            let old = self.shown.replace(frame);
            // another text in place of the one on screen, not its own letters typed or erased: how long the old one was
            // there, for the log; only with no key of the user since it appeared, else a letter off the
            // hint replaced it, which is typing, not the field's flicker
            // a reply being written lengthens the hint at its end word by word: the same suggestion, not another
            let other = old.as_ref().is_some_and(|o| !continues(&o.text, &text));
            if other && !self.key_since_shown && let Some(at) = self.shown_at {
                self.emit(RuntimeEvent::SuggestionReplaced { shown_ms: self.now.saturating_sub(at) });
            }
            if old.is_none() || replaces_fading || other {
                self.shown_at = Some(self.now);
                self.key_since_shown = false;
            }
        } else {
            self.trace_skip(if self.hint_suspended() { "motion_suspended" } else { "cannot_draw" });
            self.hook.clear_preview();
            self.view.hide();
            if self.shown.take().is_some() {
                self.hidden(HideReason::CannotDraw);
            }
        }
        self.suggester.set_suggestion_drawn(false);
    }

    /// Draw a hint frame through the overlay and keep its receipt, as a continuation of the current one when `continuing`.
    fn show_hint(&mut self, frame: &SuggestionFrame, anchor: Option<(u64, usize)>, continuing: bool) {
        if continuing { self.view.show_continuation(frame); } else { self.view.show(frame); }
        self.track_presentation_of(PresentationKind::Hint, continuing);
        self.trace_hint(crate::HintTrace::Submitted {
            generation: self.presentations[0].as_ref().map(|(receipt, _)| receipt.generation),
        }, anchor.map(|a| a.0));
        self.hint_lineage = anchor.zip(self.presentations[0].as_ref()).map(|(anchor, (receipt, _))|
            HintLineage { generation: receipt.generation, frame: frame.clone(), anchor });
    }

    /// The accepted text landed or the wait ran out: the rest that came meanwhile is drawn, else the
    /// hint is drawn where the caret is now.
    /// The keys the hook thread holds since the accepting key go to the application, once.
    /// The held `Tab` takes the first word once the suggestion is acknowledged on screen with a whole word
    /// in its shown part, through the ordinary acceptance path under the hook's lease, or applies the typo fix shown
    /// for the word under the caret. It goes back to the application
    /// (with the keys held after it, in order) when the logic knows no suggestion is coming: nothing is asked for and
    /// nothing is waiting to be drawn. The deadline is the timer's.
    fn settle_await_tab(&mut self, now: u64) {
        let Some(wait) = self.await_tab.clone() else { return };
        if !self.hook.accept_lease_valid(wait.lease) {
            self.give_back_awaited_tab();
            return;
        }
        // a key reached the field before the Tab: its reading comes first
        if self.key_at.is_some() || self.pending_accept.is_some() { return; }
        let Some(reading) = self.reading.as_ref() else { return };
        let field = (reading.field.before.clone(), reading.field.after.clone());
        match &wait.field {
            Some(first) if *first != field => {
                self.give_back_awaited_tab();
                return;
            }
            Some(_) => {}
            None => if let Some(w) = self.await_tab.as_mut() { w.field = Some(field); },
        }
        if let Some(command) = self.awaited_tab_command(now) {
            self.await_tab = None;
            self.key_since_shown = true;
            if matches!(command, Command::ApplySwap { .. }) {
                // the fix of the word under the caret came on screen; Tab is its key. The fix goes in
                // through the ordinary path, then the keys held behind the Tab follow it; the Tab itself is spent.
                self.handle_command(command, now, None);
                self.hook.finish_accept(wait.lease, false);
            } else {
                self.keys_held_for_accept = Some(wait.lease);
                self.handle_command(command, now, None);
            }
            return;
        }
        let asking = self.published.as_ref().is_some_and(|(keys, _)| keys.hint_pending);
        // a suggestion or a typo fix on its way to the screen
        let drawing = self.shown.is_some() || self.hint_preparation_pending || self.fix.is_some();
        if !asking && !drawing { self.give_back_awaited_tab(); }
    }

    /// What `Tab` would do now against the published snapshot and its receipts: the hook's own gate, the same decision.
    fn awaited_tab_command(&self, now: u64) -> Option<Command> {
        let (keys, checks) = self.published.as_ref()?;
        let reading = self.reading.as_ref()?;
        let chord = keys.bindings.accept_word?;
        let visibility = checks.visibility_for(reading.target.foreground, reading.target.focus, reading.target.pid);
        let mut gate = writepilot_core::keys::KeyGate::default();
        gate.publish(keys.clone());
        let press = writepilot_core::keys::KeyEvent { scan: chord.scan, mods: chord.mods, down: true, numpad: None, own: false };
        match gate.decide_with_visibility(press, now, visibility) {
            writepilot_core::keys::Decision::Swallow(Some(command @ (Command::AcceptWord { .. } | Command::ApplySwap { .. }))) => Some(command),
            _ => None,
        }
    }

    /// The waiting `Tab` goes to the application, then the keys held behind it. The hook first gets an empty snapshot,
    /// as before any replay from an old offer (`cancel_acceptance`): the returned `Tab` passes the gate as the
    /// program's own input, so without it a second `Tab` from the queue would wait again on the snapshot taken before
    /// the first one and, with the focus moved by the first, be dropped or take a word after the tab. The `Tab` changes
    /// the field (a tab character, another field): a fresh reading follows it.
    fn give_back_awaited_tab(&mut self) {
        if let Some(wait) = self.await_tab.take() {
            self.hook.publish(KeySnapshot::default());
            self.published = None;
            self.hook.finish_accept(wait.lease, true);
            self.key_at = Some(self.key_at.map_or(self.now, |t| t.max(self.now)));
            self.field.read_after_key();
        }
    }

    fn release_keys_held_for_accept(&mut self) {
        if let Some(lease) = self.keys_held_for_accept.take() {
            if let Some(probe) = self.confirmed_remainder.take().and_then(|r| r.probe) {
                probe.cancel();
            }
            self.hook.finish_accept(lease, std::mem::take(&mut self.accept_replay));
        }
    }

    fn cancel_acceptance(&mut self, replay: bool, reason: AcceptanceCancelReason, now: u64) {
        if self.keys_held_for_accept.is_some() {
            // Invalidate before the hook can replay a second Tab from the old offer.
            self.hook.publish(KeySnapshot::default());
            self.published = None;
        }
        if let Some(pending) = self.pending_accept.take() {
            pending.request.cancellation.cancel();
            self.emit(RuntimeEvent::AcceptanceCancelled { id: pending.request.id, at_ms: now, reason, replay_requested: replay });
        }
        if let Some(probe) = self.confirmed_remainder.take().and_then(|r| r.probe) {
            probe.cancel();
        }
        if let Some(lease) = self.keys_held_for_accept.take() { self.hook.finish_accept(lease, replay); }
        self.accept_release_wait = false;
        self.hint_preparation_pending = false;
        self.accept_replay = false;
        self.accept_hold = None;
        self.accept_geometry = None;
        self.held_show = None;
        self.wheel_while_accepting = false;
    }

    pub fn pump_accept(&mut self, now: u64) {
        for result in self.hook.poll_accept() {
            if self.pending_accept.as_ref().is_none_or(|p| p.request.id != result.id || p.request.target != result.target || p.request.lease != result.lease) { continue; }
            let pending = self.pending_accept.take().unwrap();
            let current = self.reading.as_ref().is_some_and(|r| r.target == result.target);
            if !current || pending.request.cancellation.cancelled() {
                let reason = if !current { AcceptanceCancelReason::ResultTargetChanged } else { AcceptanceCancelReason::ResultCancelled };
                // The matching result already took pending_accept; report its cancellation
                // here so it remains observable without emitting twice from the cleanup.
                self.emit(RuntimeEvent::AcceptanceCancelled { id: pending.request.id, at_ms: now, reason, replay_requested: false });
                self.cancel_acceptance(false, reason, now);
                continue;
            }
            let accepted = result.outcome.result.is_ok() || result.outcome.mutation == MutationRisk::Confirmed;
            if accepted {
                // Actual field confirmation owns accounting; a partial packet may still
                // have inserted all text and remains useful as a diagnostic only.
                if let Err(error) = result.outcome.result {
                    self.emit(RuntimeEvent::InputFailed { action: InputAction::Insert, error });
                }
                self.accept_hold = Some(now + ACCEPT_DISPLAY_FALLBACK_MS);
                self.accept_geometry = Some(AcceptedGeometry { target: pending.request.target.clone(),
                    prefix: writepilot_replace::preview::canonical(&format!("{}{}", pending.request.before, pending.request.text)),
                    original_chars: writepilot_replace::preview::canonical(&pending.request.before).chars().count(),
                    after: writepilot_replace::preview::canonical(&pending.request.after) });
                self.accept_release_wait = true;
                let mut effects = pending.effects;
                if self.held_show.is_some() {
                    // A newer streamed remainder supersedes the effect prepared
                    // at the keypress, including Hide if that word was then last.
                    effects.retain(|effect| !matches!(effect, Effect::Show { .. } | Effect::Hide(HideReason::Accepted)));
                }
                self.run(effects, now);
                self.field.read_after_key();
            } else {
                let error = result.outcome.result.unwrap_err();
                let replay = result.outcome.mutation == MutationRisk::None && same_target(&error);
                self.emit(RuntimeEvent::InputFailed { action: InputAction::Insert, error });
                let fx = self.suggester.on_insert_failed(replay);
                self.run(fx, now);
                self.finish();
                self.release_keys_held_for_accept();
                self.accept_hold = None;
                self.held_show = None;
                self.wheel_while_accepting = false;
                self.field.read_now();
            }
            // A read queued before insertion is not a fresh negative confirmation.
            // Replaying it with `now` could erase an already-confirmed edit after 350 ms.
            // The requested post-result reading will confirm text and current geometry.
            if let Some(reading) = pending.reading.filter(|r| !accepted
                || r.field.before != pending.request.before || r.field.after != pending.request.after
                || r.field.has_selection) {
                self.last_seq = reading.seq.saturating_sub(1);
                self.on_reading(reading, now);
            }
        }
        if self.pending_accept.as_ref().is_some_and(|p| now >= p.request.lease.deadline_ms) {
            // Hook expiry owns the actual replay. Cancel a provider still returning after
            // that boundary; its late result cannot touch a later acceptance.
            self.cancel_acceptance(true, AcceptanceCancelReason::DeadlineExpired, now);
            let fx = self.suggester.on_insert_failed(false);
            self.run(fx, now);
            self.field.read_now();
        }
        self.finish();
    }

    fn probing_remainder(&self) -> bool {
        self.confirmed_remainder.as_ref().is_some_and(|r| r.probe.is_some())
    }

    fn probe_confirmed_remainder(&mut self) -> bool {
        let (Some(remainder), Some(reading), Some(lease)) = (
            self.confirmed_remainder.as_mut(), self.reading.as_ref(), self.keys_held_for_accept,
        ) else { return false };
        if self.moving.is_some() || self.scroll.is_some() || self.key_at.is_some() || self.now >= lease.deadline_ms
            || !remainder.geometry.matches_exactly(reading) || self.fix.is_some() || self.list.is_some() {
            return false;
        }
        let mut candidate = self.suggester.keys_for_confirmed_remainder();
        candidate.valid_until = candidate.valid_until.min(reading.at_ms.saturating_add(STALE_MS));
        if candidate.offered.is_none() || self.now >= candidate.valid_until { return false; }
        let target = writepilot_hook::Target { foreground: reading.target.foreground,
            focus: reading.target.focus, pid: reading.target.pid, element_id: reading.target.element_id.clone() };
        let cancel = AcceptCancellation::default();
        if !self.hook.continue_accept(target, lease, candidate, cancel.clone()) {
            cancel.cancel();
            return false;
        }
        remainder.probe = Some(cancel);
        true
    }

    fn current_remainder_accepts(&self, command: &Command) -> bool {
        let Some(offer) = self.suggester.keys_for_confirmed_remainder().offered else { return false };
        match *command {
            Command::AcceptWord { lineage, from, to, .. } | Command::AcceptAll { lineage, from, to } => {
                // The hook selected the range from the confirmed snapshot. A
                // stream that grows before this reply does not extend that range.
                lineage == offer.lineage && from == offer.start && to <= offer.end
            }
            _ => false,
        }
    }

    fn release_accept_hold(&mut self) {
        self.accept_hold = None;
        if self.accept_geometry.is_some() {
            self.field.read_now();
            return;
        }
        // After `Tab` too: the wheel turned while the text
        // went in, or the caret stands out of the field, and the rest would be drawn at a caret the user scrolled
        // away. It is hidden as for a scroll and comes back once the caret has stayed put inside the field. A hint in
        // the field itself scrolls with the text (item 5).
        let wheel = std::mem::take(&mut self.wheel_while_accepting);
        let caret_out = self.reading.as_ref().is_some_and(|r| r.geometry.caret.is_some() && !caret_in_field(&r.geometry));
        if (wheel || caret_out) && !self.hint_in_host && self.scroll.is_none() {
            self.held_show = None;
            self.hook.clear_preview();
            self.hide_for_motion(HideReason::FieldScrolled);
            self.suggester.set_suggestion_drawn(false);
            self.scroll = Some(ScrollWatch { changed_at: self.now, read_asked: false });
            return;
        }
        match self.held_show.take() {
            Some(text) => self.show(text),
            None => self.reposition(),
        }
    }

    /// A visible suggestion was just hidden: how long it was on screen and why.
    fn hidden(&mut self, reason: HideReason) {
        if let Some(at) = self.shown_at.take() {
            self.emit(RuntimeEvent::SuggestionHidden { shown_ms: self.now.saturating_sub(at), reason });
        }
    }

    /// The caret moved, the field scrolled or the font changed under a visible suggestion: draw it where it is now.
    /// A suggestion that could not be drawn is tried again with the geometry just read.
    fn reposition(&mut self) {
        if self.hint_suspended() || self.reading.is_none() || self.accept_hold.is_some() || self.accept_geometry.is_some()
            || self.fading.is_some() || self.probing_remainder() {
            return;
        }
        let prepared = std::mem::take(&mut self.preview_redraw_after_read);
        let text = match (self.suggester.undrawn(), self.shown.as_ref()) {
            (Some(text), _) => text.to_string(),
            (None, Some(old)) => old.text.clone(),
            (None, None) => return,
        };
        let choice = self.font_choice();
        let Some(r) = self.reading.as_ref() else {
            return;
        };
        let new = frame(text, r, &choice);
        let frame_unchanged = self.shown.as_ref() == Some(&new);
        if !prepared && frame_unchanged && self.accept_release_wait && !self.hint_in_host
            && self.presentations[PresentationKind::Hint as usize].as_ref().is_some_and(|(receipt, target)|
                *target == r.target && receipt.status() == PresentationStatus::Pending)
        {
            // Replacing this in-flight draw would revoke the receipt the buffered Tab is waiting on.
            return;
        }
        if prepared || self.suggester.undrawn().is_some() || !frame_unchanged {
            self.put(new);
        }
    }

    fn report_field(&mut self, r: &Reading) {
        let status = FieldStatus {
            app: r.field.app.clone(),
            domain: r.field.domain.clone(),
            level: r.level,
            caret_known: r.geometry.caret.is_some(),
        };
        if self.field_status.as_ref() != Some(&status) {
            self.field_status = Some(status.clone());
            self.emit(RuntimeEvent::Field(status));
        }
        let help = (r.accessibility_setup_needed || r.accessibility_off).then(|| {
            (
                r.field.app.clone(),
                r.accessibility_setup_needed,
                r.accessibility_off,
            )
        });
        if help != self.help {
            match help.clone() {
                Some((app, setup_needed, accessibility_off)) => {
                    self.emit(RuntimeEvent::AccessibilitySetup {
                        app,
                        setup_needed,
                        accessibility_off,
                    })
                }
                None => self.emit(RuntimeEvent::AccessibilitySetupGone),
            }
            self.help = help;
        }
    }

    /// After every input: report a changed silence reason, place the field icon and give the hook the new snapshot.
    fn track_presentation(&mut self, kind: PresentationKind) {
        self.track_presentation_of(kind, false);
    }

    /// A continuation's view already superseded the receipt it continues: revoking it here would break the lineage.
    fn track_presentation_of(&mut self, kind: PresentationKind, continuing: bool) {
        let index = kind as usize;
        if let Some((old, _)) = self.presentations[index].take() && !continuing { old.revoke(); }
        self.presentations[index] = self.reading.as_ref().and_then(|reading| {
            self.view.presentation(kind).filter(|receipt| receipt.kind == kind)
                .map(|receipt| (receipt, reading.target.clone()))
        });
    }

    fn poll_presentations(&mut self) {
        let mut visible = [false; 3];
        let suspended = self.hint_suspended();
        for (i, presentation) in self.presentations.iter_mut().enumerate() {
            if let Some((receipt, target)) = presentation {
                if suspended || self.reading.as_ref().is_none_or(|r| r.target != *target) {
                    receipt.revoke();
                }
                visible[i] = receipt.status() == PresentationStatus::Visible;
            }
        }
        self.suggester.set_suggestion_drawn(visible[0] && self.shown.is_some());
        self.suggester.set_fix_drawn(self.fix.is_none() || visible[1]);
        self.suggester.set_list_drawn(visible[2] && self.list.is_some());
        if visible[0] && self.shown.is_some() {
            if let Some((id, asked_at)) = self.pending_shown_event.take() {
                if let Some(a) = self.asked.get_mut(&id) { a.shown = true; }
                self.shown_at = Some(self.now);
                self.emit(RuntimeEvent::SuggestionShown { at_ms: self.now, latency_ms: self.now.saturating_sub(asked_at) });
            }
        }
    }

    fn presentation_check(&self, kind: PresentationKind) -> Option<writepilot_hook::PresentationCheck> {
        let (receipt, target) = self.presentations[kind as usize].as_ref()?;
        if self.hint_suspended() || self.reading.as_ref().is_none_or(|r| r.target != *target) { return None; }
        let receipt = receipt.clone();
        // A hint frame drawn for the current offer reports how much of it its lineage has shown, in the offer's
        // coordinates; any other receipt is visible as a whole or not at all.
        // A streamed frame may end inside a word (the engine reports a word on its first token): the bound goes down
        // to the end of the last whole word, so Tab never types part of a word.
        let bounds = self.hint_lineage.as_ref().filter(|lineage| kind == PresentationKind::Hint && !self.hint_in_host
            && lineage.generation == receipt.generation)
            .and_then(|lineage| self.suggester.shown_offer().filter(|(reply, start, _)| (*reply, *start) == lineage.anchor))
            .map(|(_, start, rest)| (start, word_content_ends(rest).into_iter().map(|end| start + end).collect::<Vec<_>>()));
        let check = match bounds {
            Some((start, ends)) => writepilot_hook::PresentationCheck::bounded(receipt.generation, move || receipt.visible_len()
                .map(|shown| if shown == usize::MAX { shown } else {
                    let bound = start.saturating_add(shown);
                    ends.iter().rev().copied().find(|&end| end <= bound).unwrap_or(start)
                })),
            None => writepilot_hook::PresentationCheck::new(receipt.generation,
                move || receipt.status() == PresentationStatus::Visible),
        };
        if kind == PresentationKind::Hint && !self.hint_in_host
            && let Some(clearer) = self.view.panel_input_clearer() {
            return Some(check.with_panel_clearer(move |generation| clearer(generation)));
        }
        Some(check)
    }

    /// Quiet mode: the focus has no field (the last accepted reading) or a program holds the screen in
    /// exclusive full screen, and nothing of ours is shown, pending or holding keys.
    fn quiet_wanted(&self) -> bool {
        (self.field_absent || self.fullscreen)
            && self.shown.is_none() && self.fix.is_none() && self.list.is_none() && self.fading.is_none()
            && self.held_show.is_none() && !self.hint_in_host && !self.hint_preparation_pending
            && !self.preview_redraw_after_read && self.presentations.iter().all(Option::is_none)
            && !self.preview_status.is_some_and(|status| status.active || status.lines > 0)
            && self.rewrite.is_none() && self.rewrite_due.is_none() && self.rewrite_check.is_none()
            && !self.accepting() && self.confirmed_remainder.is_none() && self.space_due.is_none()
            // a Tab waiting for its suggestion holds the keys behind it until it is taken or given back
            && self.await_tab.is_none()
            && self.alt_tab.is_none() && self.asked.is_empty() && !self.suggester.wants_fresh_readings()
    }

    /// Gives a changed quiet mode to the hook and the field reader; an unchanged one is not sent again.
    fn apply_quiet(&mut self) {
        let quiet = self.quiet_wanted();
        if quiet != self.quiet {
            self.quiet = quiet;
            self.hook.set_quiet(quiet);
            self.field.set_quiet(quiet);
        }
    }

    fn finish(&mut self) {
        self.sync_rewrite_source();
        self.view.poll();
        let layout_ready = self.view.poll_wrap();
        let host_ready = self.hook.poll_preview();
        let preview_status=self.hook.preview_status();
        if self.preview_status!=preview_status {
            self.preview_status=preview_status;
            if let Some(status)=preview_status { self.emit(RuntimeEvent::NativePreview(status)); }
        }
        if (layout_ready || host_ready) && !self.preview_redraw_after_read {
            self.preview_redraw_after_read = true;
            self.field.read_now();
        }
        self.poll_presentations();
        let mut silence = self.suggester.silence();
        if silence == Some(Silence::CaretUnknown) && self.presentations.iter().flatten().any(|(r, _)| r.status() == PresentationStatus::Pending) {
            // Geometry is known; the renderer has not answered yet. Do not turn that
            // short interval into a false "caret unknown" diagnostic on every token.
            silence = self.silence.flatten();
        }
        if self.silence != Some(silence) {
            self.silence = Some(silence);
            self.emit(RuntimeEvent::Silence(silence));
        }
        self.place_icon(silence);
        self.apply_quiet();
        if self.probing_remainder() {
            if self.keys_held_for_accept.is_some_and(|lease| self.now >= lease.deadline_ms) {
                self.release_keys_held_for_accept();
                self.release_accept_hold();
            } else {
                return;
            }
        }
        if self.key_at.is_some() {
            return;
        }
        let offered = self.presentation_check(PresentationKind::Hint);
        let fix = self.presentation_check(PresentationKind::Fix);
        let list = self.presentation_check(PresentationKind::List);
        // Publish eligible candidates now, gated by the same atomic receipts the
        // renderer completes. The hook does not need a later runtime turn to accept.
        self.suggester.set_suggestion_drawn(self.shown.is_some() && offered.is_some());
        self.suggester.set_fix_drawn(self.fix.is_none() || fix.is_some());
        self.suggester.set_list_drawn(self.list.is_some() && list.is_some());
        let mut keys = self.suggester.keys();
        self.poll_presentations(); // retain actual visibility for diagnostics/core state
        let checks = writepilot_hook::PresentationChecks {
            target: self.reading.as_ref().map(|r| writepilot_hook::Target { foreground: r.target.foreground,
                focus: r.target.focus, pid: r.target.pid, element_id: r.target.element_id.clone() }),
            offered,
            swap: if self.fix.is_some() { fix } else { list.clone() },
            pick: list,
        };
        if self.pending_accept.is_some() {
            keys.offered = None;
            keys.swap = None;
            keys.pick = None;
        }
        // the snapshot is as old as the reading it rests on, not as the moment the loop got to it: a reading that came
        // late (a slow field, a busy loop) does not stretch how long the hook takes keys by it
        if let Some(r) = self.reading.as_ref() {
            keys.valid_until = keys.valid_until.min(r.at_ms.saturating_add(STALE_MS));
        }
        let published = (keys, checks);
        if self.published.as_ref() != Some(&published) {
            self.hook.publish_presented(published.0.clone(), published.1.clone());
            self.published = Some(published);
        }
        self.settle_await_tab(self.now);
        // Rendering cannot reveal a tracked surface until the hook has its exact
        // candidate. Once it does, both physical and replayed keys read that receipt.
        for (receipt, target) in self.presentations.iter().flatten() {
            if !self.hint_suspended() && self.reading.as_ref().is_some_and(|r| r.target == *target) {
                receipt.stage();
            }
        }
        if self.accept_release_wait && self.accept_hold.is_none() && self.pending_accept.is_none() {
            let pending_draw = self.hint_preparation_pending
                || self.presentations[0].as_ref().is_some_and(|(r, _)| r.status() == PresentationStatus::Pending);
            let expired = self.keys_held_for_accept.is_some_and(|lease| self.now >= lease.deadline_ms);
            if !pending_draw || expired {
                let failed = self.presentations[0].as_ref().is_none_or(|(r, _)| r.status() != PresentationStatus::Visible);
                if !expired && failed
                    && let Some(remainder) = self.confirmed_remainder.as_mut()
                    && !std::mem::replace(&mut remainder.retried, true)
                    && self.probe_confirmed_remainder()
                {
                    return;
                }
                self.accept_release_wait = false;
                self.release_keys_held_for_accept();
            }
        }
    }

    /// The icon stands at a field WritePilot works in and that tells its rectangle; a field kept silent
    /// as a whole has none ([`icon_hidden_by`]), and no field has one with «Show the icon at the field» off
    ///.
    fn place_icon(&mut self, silence: Option<Silence>) {
        let at: Option<(Rect, u32, Target)> = match self.reading.as_ref() {
            Some(r) if self.moving.is_none() && self.suggester.settings().show_field_icon && !silence.is_some_and(icon_hidden_by) => r
                .geometry
                .element
                .map(|e| (rect(e), r.geometry.dpi.unwrap_or(DEFAULT_DPI), r.target.clone())),
            _ => None,
        };
        // the same field told 1-2 px apart keeps its place: each new rectangle asked the application again whether the
        // place is free, and its answers differ from one asking to the next
        let steady = match (&at, &self.icon) {
            (Some((new, dpi, target)), Some((old, old_dpi, old_target))) => {
                dpi == old_dpi && target == old_target && overlay::geometry::same_icon_field(*new, *old)
            }
            (None, None) => true,
            _ => false,
        };
        if steady {
            return;
        }
        match &at {
            Some((field, dpi, target)) => self.view.show_icon(*field, *dpi, target),
            None => self.view.hide_icon(),
        }
        self.icon = at;
    }

    /// Clicks on the places of the suggestion strip: each chooses its place as its digit would, while
    /// the readings confirm the strip.
    pub fn pump_list(&mut self, now: u64) {
        // a drop of the dragged strip: it stays there (the overlay already draws it there) and the application saves
        // the place
        let moves = self.view.strip_moves();
        for &at in &moves {
            self.strip_at = Some(at);
            self.emit(RuntimeEvent::StripMoved { at });
        }
        // the shown strip is drawn again with its new place: the overlay forgets its own memory of the drop once a
        // request brings a place, so the loop and the overlay know the same place, and a later «Вернуть к курсору»
        // is a change the overlay sees
        if !moves.is_empty() && let Some(list) = self.list.clone().filter(|l| l.kind == writepilot_core::suggest::ListKind::Strip) {
            self.draw_list(list);
        }
        for (ticket, row) in self.view.list_clicks() {
            let fx = self.suggester.on_list_click(ticket, row, now);
            if !fx.is_empty() {
                self.run(fx, now);
                self.finish();
            }
        }
    }

    /// Clicks on the field icon and an Alt-click waiting for Alt to go up. A click opens the settings of the field's
    /// app or site in the application; an Alt-click types a plain `Tab` into the field.
    pub fn pump_icon(&mut self, now: u64) {
        for click in self.view.icon_clicks() {
            let Some(r) = self.reading.as_ref() else {
                continue;
            };
            if click.alt && click.button == IconButton::Left {
                let target = r.target.clone();
                if self.view.alt_held() {
                    // a key between Alt down and up: the application does not take Alt for its menu
                    if let Err(error) = self.hook.send_chord(Chord::new(SCAN_CTRL, NO_MODS), &target) {
                        self.emit(RuntimeEvent::InputFailed {
                            action: InputAction::SendKey,
                            error,
                        });
                        continue;
                    }
                }
                self.alt_tab = Some((now + ALT_CLICK_WAIT_MS, target));
            } else {
                self.emit(RuntimeEvent::IconClicked {
                    app: r.field.app.clone(),
                    domain: r.field.domain.clone(),
                });
            }
        }
        let Some((until, target)) = self.alt_tab.take() else {
            return;
        };
        if now > until {
            return;
        }
        if self.view.alt_held() {
            self.alt_tab = Some((until, target));
            return;
        }
        if let Err(error) = self.hook.send_chord(Chord::new(SCAN_TAB, NO_MODS), &target) {
            self.emit(RuntimeEvent::InputFailed {
                action: InputAction::SendKey,
                error,
            });
        }
    }

    fn emit(&self, event: RuntimeEvent) {
        let _ = self.events.send(event);
    }
}

/// Silences of the field as a whole, where WritePilot does not work (no icon). The others come and go while typing
/// (few words, a typo, a selection, text after the caret) or are switched off by the user in this field (`Esc`, «Off in
/// this app», battery), where the icon stays, so its menu can turn them back.
pub fn icon_hidden_by(silence: Silence) -> bool {
    matches!(
        silence,
        Silence::NoAccess
            | Silence::Password
            | Silence::Excluded
            | Silence::Unsupported
            | Silence::CodeEditorOff
            | Silence::CodeArea
            | Silence::GlobalOff
            | Silence::Terminal
            | Silence::SmallField
    )
}

/// How the Rewrite window names a refusal of `writepilot-replace`.
fn refusal_kind(r: &Refusal) -> RewriteRefusal {
    match r {
        Refusal::TargetChanged(_) => RewriteRefusal::FieldChanged,
        Refusal::UnverifiableMultiline => RewriteRefusal::Multiline,
        Refusal::FieldUnavailable(_) => RewriteRefusal::FieldUnavailable,
        Refusal::UnsupportedPlatform | Refusal::UnsupportedReplacement(_) => {
            RewriteRefusal::Unsupported
        }
        Refusal::InputFailed(_) => RewriteRefusal::InputFailed,
    }
}

/// The text of an accepted suggestion was not typed, but nothing says the focus left the field: the check of the
/// target did not finish or could not be made, or Windows turned the input down. The key that asked for the text
/// then goes to the application (its own check of the target still guards it). A target that did change, a hook
/// that is down and the errors of delayed keyboard input (used by Rewrite only) give no key back.
/// `new` is the hint `old` went on with: its letters typed off the start (`old` ends with `new`), or the model's next
/// words added at the end after some of its start was typed (`new` starts with a non-empty end of `old`).
fn continues(old: &str, new: &str) -> bool {
    old.ends_with(new)
        || old.char_indices().map(|(i, _)| &old[i..]).any(|end| new.starts_with(end))
}

fn same_target(error: &InputError) -> bool {
    matches!(
        error,
        InputError::TargetCheckTimedOut
            | InputError::TargetCheckTimedOutWithDetails(_)
            | InputError::TargetCheckUnavailable(_)
            | InputError::InputRejected
            | InputError::ClipboardChanged
    )
}

fn rect(r: writepilot_field::Rect) -> Rect {
    Rect {
        x: r.left,
        y: r.top,
        w: r.right - r.left,
        h: r.bottom - r.top,
    }
}

/// Where and how `text` is drawn for the field as `r` read it (in the line when the caret, the font and
/// the field's right edge are known and no text follows the caret on its line; the window wraps a long text in a
/// multi-line field and moves it to the panel in a single-line one).
/// Where the settings of an editor or terminal are on this machine.
fn editor_settings_paths(kind: crate::editor_fonts::Kind) -> Vec<std::path::PathBuf> {
    let env = |k: &str| std::env::var_os(k).map(std::path::PathBuf::from);
    crate::editor_fonts::settings_paths(kind, None, env("APPDATA").as_deref(), env("LOCALAPPDATA").as_deref())
}

/// The system interface font of Windows: a field that names no font and has no other choice draws in it.
const DEFAULT_FAMILY: &str = "Segoe UI";

fn frame(text: String, r: &Reading, choice: &FontChoice) -> SuggestionFrame {
    let g = &r.geometry;
    let caret = g.caret.map(rect);
    let field = g.element.map(rect);
    let dpi = g.dpi.unwrap_or(DEFAULT_DPI);
    let reported = g
        .font
        .clone()
        .filter(|f| f.name.is_some() && f.points.is_some());
    // the user's font for the app, else the field's, else the editor's settings, else Segoe UI. A
    // family not from the field is a guess for the window: it sizes it by the field's own text and caret, so it needs
    // the caret; without one the field's font or nothing (the panel)
    let color = g.font.as_ref().and_then(|f| f.color);
    let guess = |family: String| writepilot_field::Font { name: Some(family), points: None, color };
    // Telegram (Qt): the caret's and the line's rectangles stand at the top of a tall field while its text is drawn
    // lower (74 px at 225 % in the proxy dialog's fields), so a hint in the line
    // would stand above the text. Only the screen's pixels show where the text is: with the screen
    // context on the window fits the line anywhere in the field and draws in the line only when that fit is reliable,
    // otherwise in the panel; with it off, the panel
    let qt = r.field.framework_id.eq_ignore_ascii_case("Qt");
    let caret_for_guess = caret.filter(|_| !qt || choice.screen);
    let pixel_fit = choice.screen.then_some(if qt {
        overlay::PixelFit { range: overlay::FitRange::Field, required: true }
    } else {
        overlay::PixelFit { range: overlay::FitRange::Line, required: false }
    });
    let (font, font_guessed) = match (&choice.user, reported, caret_for_guess) {
        (Some(user), _, Some(_)) => (Some(guess(user.clone())), true),
        (_, Some(f), _) => (Some(f), false),
        (_, None, Some(_)) => match &choice.editor {
            Some(e) if !e.families.is_empty() => (Some(guess(e.families.join(", "))), true),
            _ => (Some(guess(DEFAULT_FAMILY.into())), true),
        },
        (_, None, None) => (None, false),
    };
    let geometry = Geometry {
        caret,
        font_known: font.is_some(),
        field_right: field.map(|f| f.x + f.w),
    };
    let placement = suggest::placement(&geometry, &r.field.after);
    SuggestionFrame {
        text,
        placement,
        caret,
        field,
        dpi,
        font,
        line: g.line.map(rect),
        line_before: g.line_before.as_ref().map(|(r, text)| (rect(*r), text.clone())),
        line_step: g.line_step,
        font_guessed,
        pixel_fit,
        free_lines_below: suggest::free_lines_below(&r.field.after),
        origin: crate::FrameOrigin {
            app: r.field.app.clone(),
            class_name: r.field.class_name.clone(),
            element: r.field.element,
            window: if r.target.element == r.field.element {
                (r.target.foreground, r.target.focus, r.target.pid)
            } else {
                (0, 0, 0)
            },
            level: format!("{:?}", r.level),
        },
    }
}

#[cfg(test)]
mod tests;
