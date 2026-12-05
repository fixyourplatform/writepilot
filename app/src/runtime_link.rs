//! Where the main-process loop (`writepilot_runtime`) joins the application, together with the
//! first run and the suggestion window.
//!
//! - [`runtime_settings`]: the settings of the application as the loop takes them.
//! - [`engine_config`]: the engine configuration from the choice of the first run (`Decision`: model, library bundle,
//!   device, threads), with the processor as the step down from a video card when the model fits it there.
//! - [`Recording`] wraps the first-run actions and keeps the last choice with what it was made from.
//! - [`Link`]: starts the loop over `writepilot_runtime::start` once the model is ready and a suggestion window
//!   factory is attached ([`Link::attach_view`]), starts a new loop when the choice changes the model or the device,
//!   hands every saved settings change to it (`Runtime::apply`), and folds its [`RuntimeEvent`]s into the state the
//!   diagnostics screen and the tray icon read ([`Link::diagnostics`]).
//! - The Rewrite window: [`Link`] is its [`RewriteActions`] (the actions go to the
//!   loop running at the time), and the loop's Rewrite events reach it as [`ToWindow`] ([`to_window`]) through the
//!   function given to [`Link::new`], which also logs them without any text ([`log_line`]).
//! - While the first run chooses again (another model, Stop, resume), the running loop stops first, so the choice and
//!   its speed probe see the video memory without WritePilot's own engine; while the chosen model still downloads,
//!   the model that ran before runs again, also after a restart (`ready-model.json` in the data directory).
//!   On battery with «Switch to a lighter model» the loop runs the next lighter model on disk
//!   and goes back to the chosen one on mains ([`Link::battery`]).
//! - Saved texts and Statistics for the settings window ([`Link::saved_counts`], [`Link::delete_saved`],
//!   [`Link::statistics`]): through the running loop, which holds the store; without one, from the store in the data
//!   directory directly (and nothing at all when it was never made).

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::Serialize;
use writepilot_core::catalog::{self, CatalogModel, ModelSource};
use writepilot_core::fetch::{FetchError, FetchEvent, Item, Layout};
use writepilot_core::firstrun::{Actions, user_choice};
use writepilot_core::power;
use writepilot_core::hardware::Hardware;
use writepilot_core::prompt::Context;
use writepilot_core::select::{self, Accelerator, Device};
use writepilot_core::settings::{Language, Settings};
use writepilot_core::setup::{BundleProbe, Decision, SpeedCache, UserChoice, VramNeed, user_file_id, user_file_need_bytes};
use writepilot_core::stats::{Day, MemoryStats, StatsStore};
use writepilot_core::supervisor::EngineState;
use writepilot_engine::client::{ClientConfig, Launch};
use writepilot_runtime::view::OverlayView;
use writepilot_runtime::{
    BarrierState, ContextSettings, DataStore, Deletion, EngineStatus, HookState, IconClick, InputAction, Level, Rect, RewriteAction, Runtime, RuntimeEvent, Silence,
    SqlStore, Statistics, StoreStatus, SuggestionView,
};

use crate::lock;
use crate::rewrite_window::{Event as WindowEvent, RewriteActions};

/// The settings of the application as the loop takes them: the suggestion settings, the two context sources, the
/// model of Rewrite and the user's offset from UTC (`utc_offset_min`, for the local day of Statistics). The context
/// itself (screen text, profile) the loop fills in; the Rewrite tone and length are those of the window.
pub fn runtime_settings(s: &Settings, utc_offset_min: i32) -> writepilot_runtime::Settings {
    writepilot_runtime::Settings {
        suggest: s.suggest.clone(),
        spellcheck_words: s.spellcheck_words.clone(),
        context: Context::default(),
        sources: ContextSettings { screen: s.screen_context, clipboard: s.clipboard_context },
        positioning: Some(s.positioning_enabled()),
        cloud: s.cloud.clone(),
        utc_offset_min,
        strip_at: s.strip_at.map(|p| (p.x, p.y)),
        ..writepilot_runtime::Settings::default()
    }
}

/// What the choice of the first run decided and what it decided from.
#[derive(Debug, Clone)]
pub struct Chosen {
    pub hardware: Hardware,
    pub bundles: Vec<BundleProbe>,
    pub decision: Decision,
    pub choice: Option<UserChoice>,
}

/// Where the engine and the catalog models are.
#[derive(Debug, Clone)]
pub struct Paths {
    /// `writepilot-engine.exe`.
    pub engine: PathBuf,
    /// The directory of the catalog model files.
    pub models: PathBuf,
    /// The application's data directory: the personalization store lives there.
    pub data: PathBuf,
}

/// The engine configuration from the choice. The chosen device first; from a video card the processor follows when
/// the processor bundle works and the model fits the memory there (the choice lists it among the processor's
/// candidates), so a failing card falls back to the processor.
pub fn engine_config(chosen: &Chosen, paths: &Paths) -> Result<ClientConfig, String> {
    let d = &chosen.decision;
    let id = d.model.as_deref().ok_or_else(|| d.problem.clone().unwrap_or_else(|| "no model was chosen".into()))?;
    let (Some(accelerator), Some(device), Some(lib), Some(llama_device)) = (d.accelerator, d.device, d.lib.clone(), d.llama_device.clone()) else {
        return Err(format!("the choice of {id} names no device to run it on"));
    };
    let (model_path, format, need): (PathBuf, _, Box<dyn Fn(Accelerator) -> u64>) = match catalog::model(id) {
        Some(m) => {
            let m: &'static CatalogModel = m;
            (paths.models.join(m.hf_file), m.prompt_format, Box::new(move |a| select::memory_need(m, a).bytes))
        }
        None => match &chosen.choice {
            Some(UserChoice::File { path, size_bytes, prompt_format }) if user_file_id(path, *size_bytes) == id => {
                let size = *size_bytes;
                (path.clone(), *prompt_format, Box::new(move |_| user_file_need_bytes(size)))
            }
            _ => return Err(format!("the chosen model {id} is neither in the catalog nor the own file of the settings")),
        },
    };
    let vram = |device: Device, accelerator: Accelerator| -> Option<VramNeed> {
        let gpu = chosen.hardware.gpus.get(device.gpu?)?;
        Some(VramNeed { luid: gpu.luid?, total_bytes: gpu.dedicated_memory_bytes, need_bytes: need(accelerator) + select::VRAM_HEADROOM_BYTES })
    };
    let mut launches = vec![Launch { accelerator, lib, cudart: d.cudart.clone(), device: llama_device, vram: vram(device, accelerator) }];
    if accelerator.is_gpu() {
        let cpu_fits = d.checks.iter().any(|c| c.device == Device::CPU && c.llama_device.is_some() && c.candidates.iter().any(|m| m == id));
        let cpu_bundle = chosen.bundles.iter().find(|b| b.accelerator == Accelerator::Cpu && b.failure.is_none());
        if let (true, Some(b)) = (cpu_fits, cpu_bundle) {
            launches.push(Launch { accelerator: Accelerator::Cpu, lib: b.lib.clone(), cudart: None, device: "cpu".into(), vram: None });
        }
    }
    let mut cfg = ClientConfig::new(paths.engine.clone(), model_path, format, launches);
    cfg.threads = d.threads;
    Ok(cfg)
}

/// The model of a choice as the settings name it: what ran last is kept under this name.
fn chosen_source(chosen: &Chosen) -> Option<ModelSource> {
    let id = chosen.decision.model.as_deref()?;
    if catalog::model(id).is_some() {
        return Some(ModelSource::Catalog { id: id.to_string() });
    }
    match &chosen.choice {
        Some(UserChoice::File { path, size_bytes, .. }) if user_file_id(path, *size_bytes) == id => Some(ModelSource::UserFile { path: path.clone() }),
        _ => None,
    }
}

/// The file in the data directory that names the model that ran last.
pub const READY_MODEL_FILE: &str = "ready-model.json";

/// The model that ran last, as saved in the data directory; `None` when there is none or it cannot be read.
fn saved_ready_model(data: &Path) -> Option<ModelSource> {
    serde_json::from_slice(&std::fs::read(data.join(READY_MODEL_FILE)).ok()?).ok()
}

fn save_ready_model(data: &Path, source: &ModelSource) -> std::io::Result<()> {
    std::fs::create_dir_all(data)?;
    let text = serde_json::to_vec(source).map_err(std::io::Error::other)?;
    let tmp = data.join(format!("{READY_MODEL_FILE}.tmp"));
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, data.join(READY_MODEL_FILE))
}

/// The choice with the model the loop runs on battery instead of the chosen one: the next lighter catalog
/// model whose file is complete on disk (`power::lighter_model`, for an own file `power::lighter_than` its size), on
/// the same device. `None`: nothing lighter is on disk, the chosen model runs.
pub fn lighter_choice(chosen: &Chosen, models: &Path) -> Option<Chosen> {
    let current = chosen.decision.model.as_deref()?;
    let layout = Layout { libs: PathBuf::new(), models: models.to_path_buf() };
    let on_disk: Vec<&str> = catalog::MODELS.iter().filter(|m| Item::model(&layout, m).is_ready()).map(|m| m.id).collect();
    let lighter = match (catalog::model(current), &chosen.choice) {
        (Some(_), _) => power::lighter_model(current, &on_disk)?,
        (None, Some(UserChoice::File { size_bytes, .. })) => power::lighter_than(*size_bytes, &on_disk)?,
        (None, _) => return None,
    };
    let mut c = chosen.clone();
    c.decision.model = Some(lighter.to_string());
    c.choice = None;
    Some(c)
}

/// What makes a running loop out of date: another model file, device or bundle.
fn config_key(cfg: &ClientConfig) -> String {
    let launches: Vec<String> = cfg.launches.iter().map(|l| format!("{:?}:{}:{}", l.accelerator, l.device, l.lib.display())).collect();
    format!("{}|{}|{}", cfg.model.display(), cfg.threads, launches.join(","))
}

/// The first-run actions with the last successful choice kept for the loop.
pub struct Recording<A> {
    inner: A,
    link: Arc<Link>,
}

impl<A> Recording<A> {
    pub fn new(inner: A, link: Arc<Link>) -> Recording<A> {
        Recording { inner, link }
    }
}

impl<A: Actions> Actions for Recording<A> {
    /// The running loop stops first: its engine's video memory would count as taken.
    fn hardware(&mut self) -> Result<Hardware, String> {
        self.link.pause_for_choice();
        self.inner.hardware()
    }

    fn is_ready(&mut self, item: &Item) -> bool {
        self.inner.is_ready(item)
    }

    fn fetch(&mut self, items: &[Item], cancel: &AtomicBool, events: &mut dyn FnMut(FetchEvent)) -> Result<(), FetchError> {
        self.inner.fetch(items, cancel, events)
    }

    fn probe_bundles(&mut self) -> Result<Vec<BundleProbe>, String> {
        self.inner.probe_bundles()
    }

    fn disk_free(&mut self, dir: &Path) -> Option<u64> {
        self.inner.disk_free(dir)
    }

    /// The speed probe runs without the loop's engine next to it. When the user's model is still to
    /// download, the model that ran before is chosen too and runs meanwhile.
    fn choose(&mut self, hw: &Hardware, bundles: &[BundleProbe], models: &[(&'static CatalogModel, PathBuf)], choice: Option<&UserChoice>) -> Result<Decision, String> {
        self.link.pause_for_choice();
        let decision = self.inner.choose(hw, bundles, models, choice)?;
        let waits = decision.model.is_none() && decision.download_first.is_some();
        if waits && choice.is_some() && !self.link.has_ready_choice() {
            let before = saved_ready_model(&self.link.paths.data).and_then(|s| user_choice(&s).ok());
            if let Some(before) = before.filter(|b| Some(b) != choice)
                && let Ok(d) = self.inner.choose(hw, bundles, models, Some(&before))
                && d.model.is_some()
            {
                self.link.ran_before(Chosen { hardware: hw.clone(), bundles: bundles.to_vec(), decision: d, choice: Some(before) });
            }
        }
        self.link.chosen(Chosen { hardware: hw.clone(), bundles: bundles.to_vec(), decision: decision.clone(), choice: choice.cloned() });
        Ok(decision)
    }

    fn speed_cache(&mut self) -> SpeedCache {
        self.inner.speed_cache()
    }

    fn unix_now(&mut self) -> u64 {
        self.inner.unix_now()
    }
}

/// Starts a loop: `writepilot_runtime::start` with the attached suggestion window factory.
type Starter = Box<dyn Fn(writepilot_runtime::Settings, ClientConfig, PathBuf, Sender<RuntimeEvent>) -> Runtime + Send>;

struct Inner {
    settings: writepilot_runtime::Settings,
    /// The last choice; `ready` once the first run reached the stage `ready` with it.
    chosen: Option<Chosen>,
    ready: bool,
    /// The last choice that was ready: it runs while the last choice waits for its download.
    ready_before: Option<Chosen>,
    /// A first-run round is choosing: no loop runs.
    paused: bool,
    /// The machine runs on battery (the loop's [`RuntimeEvent::Battery`]).
    on_battery: bool,
    starter: Option<Starter>,
    runtime: Option<(String, Runtime)>,
    /// Why the engine configuration could not be made from the ready choice.
    config_problem: Option<String>,
}

/// The loop as the application holds it.
pub struct Link {
    paths: Paths,
    events: Sender<RuntimeEvent>,
    inner: Mutex<Inner>,
    diag: Arc<Mutex<Folded>>,
}

impl Link {
    /// The link with the settings loaded at start; the events of every loop it starts are folded on a thread of its own,
    /// which also hands each of them to `on_event` first (the Rewrite window, the log).
    pub fn new(paths: Paths, settings: &Settings, utc_offset_min: i32, on_event: impl Fn(&RuntimeEvent) + Send + 'static) -> Arc<Link> {
        let (events, rx) = channel();
        let diag = Arc::new(Mutex::new(Folded::default()));
        let fold = diag.clone();
        std::thread::Builder::new()
            .name("runtime-events".into())
            .spawn(move || fold_events(rx, &fold, on_event))
            .expect("cannot start the runtime events thread");
        Arc::new(Link {
            paths,
            events,
            inner: Mutex::new(Inner {
                settings: runtime_settings(settings, utc_offset_min),
                chosen: None,
                ready: false,
                ready_before: None,
                paused: false,
                on_battery: false,
                starter: None,
                runtime: None,
                config_problem: None,
            }),
            diag,
        })
    }

    /// The suggestion window joins here: `make_view` builds it in the loop's thread, once per loop (a new
    /// model is a new loop). The loop starts at once when the model is ready, otherwise when it gets ready.
    pub fn attach_view<V, MV>(&self, make_view: MV)
    where
        V: SuggestionView + 'static,
        MV: Fn() -> V + Send + Sync + 'static,
    {
        let make_view = Arc::new(make_view);
        let starter: Starter = Box::new(move |settings, cfg, data, events| {
            let make_view = make_view.clone();
            writepilot_runtime::start(settings, Some(cfg), Some(data), move || make_view(), events)
        });
        let mut inner = lock(&self.inner);
        inner.starter = Some(starter);
        self.refresh(&mut inner);
    }

    /// Stop accepting input and finish native cleanup before the app exits.
    pub fn shutdown(&self) {
        let runtime = {
            let mut inner = lock(&self.inner);
            inner.starter = None;
            inner.runtime.take()
        };
        drop(runtime);
    }

    /// A choice of the first run (from [`Recording`]); it takes effect when the run reaches the stage `ready`. While
    /// its model downloads, the choice that was ready before runs.
    fn chosen(&self, chosen: Chosen) {
        let mut inner = lock(&self.inner);
        inner.chosen = Some(chosen);
        inner.ready = false;
        inner.paused = false;
        inner.config_problem = None;
        self.refresh(&mut inner);
    }

    /// A first-run round chooses again: the loop and its engine stop until the choice is made.
    fn pause_for_choice(&self) {
        let mut inner = lock(&self.inner);
        inner.paused = true;
        inner.runtime = None;
    }

    fn has_ready_choice(&self) -> bool {
        lock(&self.inner).ready_before.is_some()
    }

    /// The model that ran before this start, chosen again for the time the user's model downloads.
    fn ran_before(&self, chosen: Chosen) {
        lock(&self.inner).ready_before = Some(chosen);
    }

    /// The first run reached the stage `ready`: the loop runs with this choice (a new loop if the model or the device
    /// changed).
    pub fn model_ready(&self) {
        let mut inner = lock(&self.inner);
        inner.ready = true;
        inner.paused = false;
        if let Some(chosen) = inner.chosen.clone() {
            if let Some(source) = chosen_source(&chosen) {
                // only a convenience for the next start: a failed write leaves it to the first run as before
                let _ = save_ready_model(&self.paths.data, &source);
            }
            inner.ready_before = Some(chosen);
        }
        self.refresh(&mut inner);
    }

    /// Settings were saved: the running loop takes them at once (a new loop when «Switch to a lighter model» changes
    /// the model on battery).
    pub fn apply(&self, settings: &Settings, utc_offset_min: i32) {
        let mut inner = lock(&self.inner);
        inner.settings = runtime_settings(settings, utc_offset_min);
        if let Some((_, rt)) = &inner.runtime {
            rt.apply(inner.settings.clone());
        }
        if !settings.screen_context {
            lock(&self.diag).forget_screen();
        }
        self.refresh(&mut inner);
    }

    /// The user dragged the suggestion strip (`RuntimeEvent::StripMoved`): the running loop already shows it there,
    /// a loop started later takes the place from here.
    pub fn set_strip_at(&self, at: Option<(i32, i32)>) {
        lock(&self.inner).settings.strip_at = at;
    }

    /// The loop reported battery or mains: with «Switch to a lighter model» the lighter model on battery,
    /// the chosen one on mains.
    pub fn battery(&self, on_battery: bool) {
        let mut inner = lock(&self.inner);
        if inner.on_battery != on_battery {
            inner.on_battery = on_battery;
            self.refresh(&mut inner);
        }
    }

    fn refresh(&self, inner: &mut Inner) {
        if inner.paused {
            return;
        }
        let waits = inner.chosen.as_ref().is_some_and(|c| c.decision.model.is_none() && c.decision.download_first.is_some());
        let chosen = match (inner.ready, waits) {
            (true, _) => inner.chosen.clone(),
            (false, true) => inner.ready_before.clone(),
            (false, false) => None,
        };
        let Some(mut chosen) = chosen else { return };
        if inner.on_battery
            && inner.settings.suggest.battery.lighter_model
            && let Some(lighter) = lighter_choice(&chosen, &self.paths.models)
        {
            chosen = lighter;
        }
        let cfg = match engine_config(&chosen, &self.paths) {
            Ok(cfg) => cfg,
            Err(e) => {
                inner.config_problem = Some(e);
                return;
            }
        };
        inner.config_problem = None;
        let key = config_key(&cfg);
        if inner.runtime.as_ref().is_some_and(|(k, _)| *k == key) {
            return;
        }
        let Some(start) = inner.starter.as_ref() else { return };
        // The old loop ends (its engine and hook with it) before the new one installs its hook.
        inner.runtime = None;
        *lock(&self.diag) = Folded::default();
        let rt = start(inner.settings.clone(), cfg, self.paths.data.clone(), self.events.clone());
        inner.runtime = Some((key, rt));
    }

    /// Saved texts per app or site, the largest first.
    pub fn saved_counts(&self) -> Result<Vec<(String, u64)>, String> {
        let mut counts = match &lock(&self.inner).runtime {
            Some((_, rt)) => rt.saved_counts()?,
            None => match open_store(&self.paths.data)? {
                Some(mut store) => store.counts()?,
                None => Vec::new(),
            },
        };
        counts.retain(|(_, n)| *n > 0);
        counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Ok(counts)
    }

    /// «Delete All…» or the texts of one app or site; the profile built from them goes with them.
    pub fn delete_saved(&self, what: Deletion) -> Result<(), String> {
        if let Some((_, rt)) = &lock(&self.inner).runtime {
            return rt.delete_saved(what);
        }
        let Some(mut store) = open_store(&self.paths.data)? else { return Ok(()) };
        match what {
            Deletion::All => store.delete_all(),
            Deletion::Scope(scope) => store.delete_scope(&scope).map(|_| ()),
        }
    }

    /// Completed and rewritten words of the days `from..=to`.
    pub fn statistics(&self, from: Day, to: Day) -> Result<Statistics, String> {
        if let Some((_, rt)) = &lock(&self.inner).runtime {
            return rt.statistics(from, to);
        }
        let Some(mut store) = open_store(&self.paths.data)? else { return Ok(Statistics::default()) };
        let mut counts = MemoryStats::new();
        for (day, place, count) in store.stats(from, to)? {
            counts.add(day, &place, count);
        }
        Ok(Statistics { by_day: counts.by_day(from, to), by_place: counts.by_place(from, to), total: counts.total(from, to) })
    }

    /// The state of the loop for the diagnostics screen, with texts in `lang` (resolved).
    pub fn diagnostics(&self, lang: Language) -> Diagnostics {
        let inner = lock(&self.inner);
        let loop_state = if inner.runtime.is_some() {
            LoopState::Running
        } else if inner.config_problem.is_some() {
            LoopState::EngineConfig
        } else if !inner.ready || inner.paused {
            LoopState::NoModel
        } else {
            LoopState::NotStarted
        };
        let running = inner.runtime.is_some();
        let config_problem = inner.config_problem.clone();
        drop(inner);
        let mut d = lock(&self.diag).view(lang, Instant::now());
        if !running {
            // Events of an ended loop do not describe anything running.
            d = Diagnostics::default();
        }
        d.loop_state = loop_state;
        d.loop_problem = config_problem;
        d
    }

    /// The personalization store: as the running loop last reported it, otherwise as the data directory holds it;
    /// `None` when it was never made.
    pub fn store(&self) -> Option<StoreView> {
        if lock(&self.inner).runtime.is_some() {
            return lock(&self.diag).store.clone();
        }
        match open_store(&self.paths.data) {
            Ok(Some(store)) => Some(StoreView::of(&store.status())),
            Ok(None) => None,
            Err(e) => Some(StoreView::of(&StoreStatus::Failed(format!("the database could not be opened: {e}")))),
        }
    }
}

/// The store as the Personalization section and the diagnostics show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub struct StoreView {
    /// `ready`, `unavailable` (exists, cannot be read: nothing is recorded until «Delete All…») or `failed`.
    #[cfg_attr(test, serde(deserialize_with = "crate::leak::str"))]
    pub state: crate::Fixed,
    /// The technical reason, never recorded text.
    pub reason: Option<String>,
}

impl StoreView {
    fn of(s: &StoreStatus) -> StoreView {
        match s {
            StoreStatus::Ready => StoreView { state: "ready", reason: None },
            StoreStatus::Unavailable(r) => StoreView { state: "unavailable", reason: Some(r.clone()) },
            StoreStatus::Failed(r) => StoreView { state: "failed", reason: Some(r.clone()) },
        }
    }
}

/// The suggestion window of the loop (`crates/overlay` through `OverlayView`). A window that cannot be made is logged
/// and the loop runs on without showing suggestions (the diagnostics screen then shows no suggestion times).
pub struct WindowView {
    inner: Option<OverlayView>,
    app: crate::host::App,
    /// When the geometry of a field (program and element) was last logged.
    logged: std::collections::HashMap<(String, u64), std::time::Instant>,
    trace: crate::hint_trace::Trace,
    pending_geometry: Option<(writepilot_runtime::Presentation, writepilot_runtime::SuggestionFrame)>,
}

/// The geometry log writes a field at most this often.
const GEOMETRY_LOG_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

impl WindowView {
    // A hide or a newer submission can consume the pending receipt between polls.
    fn retire_trace(&mut self, reason: &str) {
        if !self.pending_geometry.as_ref().is_some_and(|(_, frame)| frame.origin.app.eq_ignore_ascii_case("notepad.exe")) {
            return;
        }
        self.poll();
        if let Some((receipt, _)) = self.pending_geometry.take() {
            self.trace.write(serde_json::json!({"stage":"retired","generation":receipt.generation,
                "status":format!("{:?}", receipt.status()),"reason":reason}));
        }
    }

    /// Called in the loop's thread: the window and its DirectWrite measurer live there.
    pub fn start(app: &crate::host::App) -> WindowView {
        let inner = match OverlayView::start() {
            Ok(v) => {
                crate::log_line(app, serde_json::json!({"event": "suggestion_window", "started": true}));
                Some(v)
            }
            Err(e) => {
                crate::log_line(app, serde_json::json!({"event": "suggestion_window", "started": false, "error": e}));
                None
            }
        };
        let trace = crate::hint_trace::Trace::new(Some(app.local.join("logs")));
        WindowView { trace, inner, app: app.clone(), logged: std::collections::HashMap::new(), pending_geometry: None }
    }
}

impl SuggestionView for WindowView {
    fn hint_trace(&mut self, reading: &writepilot_runtime::Reading, stage: writepilot_runtime::HintTrace, ticket: Option<u64>) {
        self.trace.record(reading, stage, ticket);
    }
    fn hint_is_inline(&self) -> bool {
        self.inner.as_ref().is_some_and(|view| view.hint_is_inline())
    }
    fn prepare_hint_input(&mut self) -> bool {
        self.inner.as_mut().is_some_and(|view| view.prepare_hint_input())
    }
    fn input_clearer(&self) -> Option<writepilot_runtime::InputClearer> { self.inner.as_ref()?.input_clearer() }
    fn panel_input_clearer(&self) -> Option<writepilot_runtime::PanelInputClearer> { self.inner.as_ref()?.panel_input_clearer() }
    fn clear_for_input(&mut self) -> Option<writepilot_runtime::InputClearance> {
        self.retire_trace("input");
        self.pending_geometry = None;
        self.inner.as_mut()?.clear_for_input()
    }
    fn prepare_wrap(&mut self, frame: &writepilot_runtime::SuggestionFrame) -> writepilot_runtime::PreviewPreparation {
        self.inner.as_mut().map_or(writepilot_runtime::PreviewPreparation::Unavailable, |view| view.prepare_wrap(frame))
    }
    fn poll_wrap(&mut self) -> bool { self.inner.as_mut().is_some_and(|view| view.poll_wrap()) }
    fn presentation(&self, kind: writepilot_runtime::PresentationKind) -> Option<writepilot_runtime::Presentation> {
        self.inner.as_ref()?.presentation(kind)
    }
    fn poll(&mut self) {
        use writepilot_runtime::PresentationStatus;
        let Some((receipt, frame)) = self.pending_geometry.as_ref() else { return; };
        match receipt.status() {
            PresentationStatus::Pending => return,
            status @ (PresentationStatus::Failed | PresentationStatus::Revoked) => {
                if frame.origin.app.eq_ignore_ascii_case("notepad.exe") {
                    self.trace.write(serde_json::json!({"stage":"receipt","generation":receipt.generation,"status":format!("{status:?}")}));
                }
                self.pending_geometry = None;
                return;
            }
            PresentationStatus::Visible => {}
        }
        let (receipt, frame) = self.pending_geometry.take().unwrap();
        let Some(v) = self.inner.as_ref() else { return; };
        let drawn = v.drawn(std::time::Duration::ZERO);
        if frame.origin.app.eq_ignore_ascii_case("notepad.exe") {
            let mut row = writepilot_runtime::view::geometry_line(&frame, &drawn);
            row["stage"] = "visible_receipt".into();
            row["generation"] = receipt.generation.into();
            self.trace.write(row);
        }
        if drawn.mode.is_none() { return; }
        let key = (frame.origin.app.clone(), frame.origin.element);
        let now = std::time::Instant::now();
        if self.logged.get(&key).is_some_and(|t| now.duration_since(*t) < GEOMETRY_LOG_EVERY) { return; }
        if self.logged.len() > 256 { self.logged.clear(); }
        self.logged.insert(key, now);
        crate::log_line(&self.app, writepilot_runtime::view::geometry_line(&frame, &drawn));
    }

    fn text_width(&mut self, text: &str, font: &writepilot_runtime::Font, dpi: u32) -> Option<i32> {
        self.inner.as_mut()?.text_width(text, font, dpi)
    }
    fn show(&mut self, frame: &writepilot_runtime::SuggestionFrame) {
        self.retire_trace("replaced");
        let Some(v) = self.inner.as_mut() else { return };
        v.show(frame);
        self.pending_geometry = v.presentation(writepilot_runtime::PresentationKind::Hint)
            .map(|receipt| (receipt, frame.clone()));
    }
    fn show_continuation(&mut self, frame: &writepilot_runtime::SuggestionFrame) {
        self.retire_trace("continued");
        let Some(v) = self.inner.as_mut() else { return };
        v.show_continuation(frame);
        self.pending_geometry = v.presentation(writepilot_runtime::PresentationKind::Hint)
            .map(|receipt| (receipt, frame.clone()));
    }
    fn hide(&mut self) {
        self.retire_trace("hidden");
        self.pending_geometry = None;
        if let Some(v) = self.inner.as_mut() {
            v.hide();
        }
    }
    fn hide_at_once(&mut self) {
        self.retire_trace("hidden_now");
        self.pending_geometry = None;
        if let Some(v) = self.inner.as_mut() { v.hide_at_once(); }
    }
    fn show_fix(&mut self, frame: &writepilot_runtime::SuggestionFrame, typed: &str) {
        if let Some(v) = self.inner.as_mut() {
            v.show_fix(frame, typed);
        }
    }
    fn hide_fix(&mut self) {
        if let Some(v) = self.inner.as_mut() {
            v.hide_fix();
        }
    }
    fn show_list(&mut self, frame: &writepilot_runtime::ListFrame) {
        if let Some(v) = self.inner.as_mut() {
            v.show_list(frame);
        }
    }
    fn hide_list(&mut self) {
        if let Some(v) = self.inner.as_mut() {
            v.hide_list();
        }
    }
    fn show_icon(&mut self, field: Rect, dpi: u32, target: &writepilot_runtime::Target) {
        if let Some(v) = self.inner.as_mut() {
            v.show_icon(field, dpi, target);
        }
    }
    fn hide_icon(&mut self) {
        if let Some(v) = self.inner.as_mut() {
            v.hide_icon();
        }
    }
    fn icon_clicks(&mut self) -> Vec<IconClick> {
        self.inner.as_mut().map(|v| v.icon_clicks()).unwrap_or_default()
    }
    fn list_clicks(&mut self) -> Vec<(u64, usize)> {
        self.inner.as_mut().map(|v| v.list_clicks()).unwrap_or_default()
    }
    fn alt_held(&self) -> bool {
        self.inner.as_ref().is_some_and(|v| v.alt_held())
    }
    /// Hides the windows from screen capture; what came of it goes to the log (a Windows below 10 2004 keeps the windows visible).
    fn hide_from_capture(&mut self, hidden: bool) {
        let Some(v) = self.inner.as_mut() else { return };
        let overlay = v.overlay();
        let after = overlay.hide_from_capture(hidden);
        let error = overlay.wait_frame(after, std::time::Duration::from_millis(500)).err();
        let unavailable = overlay.status().capture_exclusion_unavailable;
        crate::log_line(
            &self.app,
            serde_json::json!({"event": "hide_from_capture", "asked": hidden, "unavailable": unavailable, "error": error}),
        );
    }
}

/// The personalization store in the data directory while no loop holds it; `None` when it was never made (nothing
/// was recorded or counted yet), so looking at the settings does not create it.
fn open_store(data: &Path) -> Result<Option<SqlStore>, String> {
    if !data.join(writepilot_store::DATABASE_FILE).exists() {
        return Ok(None);
    }
    SqlStore::open_protected(data).map(Some)
}

fn fold_events(rx: Receiver<RuntimeEvent>, diag: &Mutex<Folded>, on_event: impl Fn(&RuntimeEvent)) {
    for e in rx {
        on_event(&e);
        lock(diag).fold(e, Instant::now());
    }
}

/// A suggestion hidden sooner than this after it appeared is logged with its reason.
pub const BRIEF_SHOW_MS: u64 = 500;

/// A line of the application log for the events that tell whether suggestions and Rewrite work: states, times and
/// lengths only — never the user's text, the app's text or the field's place. `None` for the others. The log
/// has no rotation, so a suggestion is logged only as the first one in a field after the engine got ready (`shown`
/// keeps that).
pub fn log_line(e: &RuntimeEvent, shown: &std::cell::Cell<bool>) -> Option<serde_json::Value> {
    use serde_json::json;
    if matches!(e, RuntimeEvent::Engine(EngineStatus::State(EngineState::Ready { .. })) | RuntimeEvent::Field(_)) {
        shown.set(false);
    }
    let detail = match e {
        // The reasons are the supervisor's and the engine client's own messages (worker exits, timeouts, accelerator
        // steps, the next start attempt after a stop for failures), never the user's text.
        RuntimeEvent::Engine(EngineStatus::Unavailable(reason)) => json!({"engine": "unavailable", "reason": reason}),
        // Every worker start with its accelerator and generation, the ready worker with its process id.
        RuntimeEvent::Engine(EngineStatus::State(s)) => s.log_fields(),
        RuntimeEvent::Hook(HookState::Reinstalled { probe: Some(p), .. }) => json!({
            "hook":"reinstalled", "hook_probe_at_ms":p.at_ms,
            "hook_probe_installed":p.installed,
            "hook_probe_sent":p.sent, "hook_probe_error":p.error,
            "hook_probe_send_ms":p.send_ms, "hook_probe_arrived":p.arrived,
            "hook_callbacks":p.callbacks, "hook_callbacks_total":p.callbacks_total,
        }),
        RuntimeEvent::Hook(h) => json!({"hook": match h {
            HookState::Installed => "installed",
            HookState::Reinstalled { .. } => "reinstalled",
            HookState::Unavailable { .. } => "unavailable",
            HookState::Stopped => "stopped",
        }}),
        RuntimeEvent::HookNotice(n) => json!({"hook_notice": n.code()}),
        // an unreadable field also names the reader's branch; the report filter has no such key and
        // drops it, so it stays in the local log
        RuntimeEvent::RewriteKeyPassed(r, u, element) if *r == writepilot_core::keys::RewritePass::Unreadable => {
            let mut line = json!({"rewrite_passed": r.code(), "unreadable": u.map_or("not_recorded", |u| u.code())});
            // what the reader saw of a `no_text_field` element: its UIA control type, its patterns and whether it was
            // the current focus (`null`: a RuntimeId was missing); local log only, like the code
            if let Some(e) = element {
                line["unreadable_control_type"] = json!(e.control_type);
                line["unreadable_text_pattern"] = json!(e.has_text_pattern);
                line["unreadable_value_pattern"] = json!(e.has_value_pattern);
                line["unreadable_focus_match"] = json!(e.matches_current_focus);
            }
            line
        }
        RuntimeEvent::RewriteKeyPassed(r, ..) => json!({"rewrite_passed": r.code()}),
        RuntimeEvent::InputBarrier(b) => json!({"input_barrier": b.code()}),
        RuntimeEvent::SuggestionShown { latency_ms, .. } if !shown.replace(true) => json!({"first_suggestion": true, "latency_ms": latency_ms}),
        // a suggestion that was on screen for less than BRIEF_SHOW_MS is the «appears and vanishes at once»
        // case; longer ones are ordinary and stay out of the log, which has no rotation
        RuntimeEvent::SuggestionHidden { shown_ms, reason } if *shown_ms < BRIEF_SHOW_MS => {
            json!({"suggestion_hidden": format!("{reason:?}"), "shown_ms": shown_ms})
        }
        // another text in place of a suggestion shown for less than BRIEF_SHOW_MS with no key in between,
        // and readings held as told before the caret's move: the «other text for 0.1 s» case;
        // no text
        RuntimeEvent::SuggestionReplaced { shown_ms } if *shown_ms < BRIEF_SHOW_MS => json!({"suggestion_replaced": true, "shown_ms": shown_ms}),
        RuntimeEvent::SuggestionMemory { entry, restored } => json!({"suggestion_memory": entry, "restored": restored}),
        RuntimeEvent::ReadingHeld => json!({"reading_held": true}),
        RuntimeEvent::NativePreview(s) => json!({"native_preview": {
            "reservation_phase":s.reservation_phase,"lines":s.lines,"fresh_read":s.fresh_read,
            "active":s.active,"clearing":s.clearing,"helper_ready":s.helper_ready,
            "parent_phase":s.parent_phase,"show_gate":s.show_gate,"source_refusal":s.source_refusal,
            "hresult":s.hresult,"projection_bits":s.projection_bits,
        }}),
        // Closed enum and numeric/boolean metadata only. Starts stay out of the persistent
        // log; the runtime event stream still makes them available to UI tests.
        RuntimeEvent::AcceptanceCancelled { id, at_ms, reason, replay_requested } => {
            let (code, context_bits) = reason.diagnostic_fields();
            json!({"acceptance_cancelled": id, "at_ms": at_ms,
                "reason": format!("{reason:?}"), "replay_requested": replay_requested,
                "acceptance_cancel_reason":code, "acceptance_context_bits":context_bits})
        }
        RuntimeEvent::InputFailed { action, error } => {
            json!({"input_failed": format!("{action:?}"), "error": error.to_string(), "kind": format!("{error:?}").split('(').next().unwrap_or_default()})
        }
        RuntimeEvent::RewriteStarted { text, caret, field, .. } => {
            json!({"rewrite": "started", "chars": text.chars().count(), "caret_known": caret.is_some(), "field_known": field.is_some()})
        }
        RuntimeEvent::RewriteRestarted { .. } => json!({"rewrite": "restarted"}),
        RuntimeEvent::RewriteDone { text } => json!({"rewrite": "done", "chars": text.chars().count()}),
        // The reasons are technical (fixed messages, HTTP status, window handles, COM errors), never field text or a
        // provider's answer body: crates/core cloud.rs message_en, crates/hook and crates/replace windows_impl.rs.
        RuntimeEvent::RewriteFailed { reason } => json!({"rewrite": "failed", "reason": reason}),
        RuntimeEvent::RewriteReplaced { .. } => json!({"rewrite": "replaced"}),
        // the reason of a refused replacement comes from crates/replace (fixed messages, window handles, process ids,
        // UI Automation class names and COM errors) or crates/runtime (fixed messages); the variant and the inserted
        // part are not logged
        RuntimeEvent::RewriteRefused { kind, reason, .. } => json!({"rewrite": "refused", "kind": kind, "reason": reason}),
        RuntimeEvent::RewriteCancelled => json!({"rewrite": "cancelled"}),
        RuntimeEvent::RewriteClosed { session_id } => json!({"rewrite": "closed", "session": session_id}),
        _ => return None,
    };
    let mut line = json!({"event": "runtime"});
    if let (Some(l), serde_json::Value::Object(d)) = (line.as_object_mut(), detail) {
        l.extend(d);
    }
    Some(line)
}

/// What a loop event means for the Rewrite window.
#[derive(Debug, Clone, PartialEq)]
pub enum ToWindow {
    Event(WindowEvent),
    /// The loop dropped the variant so far and writes a new one (another action, the profile deleted).
    Restart { session_id: u64, revision: u64 },
    /// Closed without replacing (`Esc` reached the loop through its hook).
    Close,
    /// The loop no longer holds this session: its view closes if still shown.
    CloseSession(u64),
    /// A key the hook caught for the window itself.
    Key(writepilot_core::rewrite_view::WindowKey),
}

/// The Rewrite events of the loop as the window takes them. The window
/// stands at the caret of the selection, or at the field when the caret is unknown.
pub fn to_window(e: &RuntimeEvent) -> Option<ToWindow> {
    Some(match e {
        RuntimeEvent::RewriteStarted { session_id, text, word_selected, spelling_language, caret, field, .. } => {
            let selection = caret.or(*field).unwrap_or(Rect { x: 0, y: 0, w: 0, h: 0 });
            ToWindow::Event(WindowEvent::Started { session_id: *session_id, text: text.clone(), word_selected: *word_selected, spelling_language: spelling_language.clone(), selection })
        }
        RuntimeEvent::RewriteToken { text } => ToWindow::Event(WindowEvent::Token(text.clone())),
        RuntimeEvent::RewriteRestarted { session_id, revision } => ToWindow::Restart { session_id: *session_id, revision: *revision },
        RuntimeEvent::RewriteDone { .. } => ToWindow::Event(WindowEvent::Finished),
        RuntimeEvent::RewriteFailed { reason } => ToWindow::Event(WindowEvent::Failed { message: reason.clone() }),
        RuntimeEvent::RewriteReplaced { .. } => ToWindow::Event(WindowEvent::Replaced),
        RuntimeEvent::RewriteRefused { kind, .. } => ToWindow::Event(WindowEvent::Refused { reason: *kind }),
        RuntimeEvent::RewriteCancelled => ToWindow::Close,
        RuntimeEvent::RewriteClosed { session_id } => ToWindow::CloseSession(*session_id),
        RuntimeEvent::RewriteKey(key) => ToWindow::Key(key.clone()),
        _ => return None,
    })
}

/// The Rewrite window's actions go to the loop running now (a new model is a new loop); without one they do nothing.
impl RewriteActions for Link {
    fn action(&self, action: RewriteAction, skills: writepilot_core::rewrite::Skills, auto_apply: bool, ownership: writepilot_runtime::RewriteOwnership) {
        if let Some((_, rt)) = &lock(&self.inner).runtime {
            rt.rewrite_action_with_skills(action, skills, auto_apply, Some(ownership));
        }
    }

    fn accept(&self, session: u64, revision: u64) {
        if let Some((_, rt)) = &lock(&self.inner).runtime {
            rt.rewrite_accept_for(session, revision);
        }
    }

    fn cancel(&self, session: u64) -> bool {
        match &lock(&self.inner).runtime {
            Some((_, rt)) => { rt.rewrite_cancel_for(session); true }
            None => false,
        }
    }

    fn focus(&self, session: u64, in_window: bool) {
        if let Some((_, rt)) = &lock(&self.inner).runtime {
            rt.rewrite_window_focus_for(session, in_window);
        }
    }
}

/// Why there are or are not suggestions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
#[serde(rename_all = "snake_case")]
pub enum LoopState {
    /// The loop runs.
    Running,
    /// No model is ready yet (it is downloaded or chosen).
    #[default]
    NoModel,
    /// The model is ready, the loop has not started: no suggestion window to show suggestions in.
    NotStarted,
    /// The ready choice gives no engine configuration (`loop_problem`).
    EngineConfig,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub struct EngineView {
    /// `starting`, `ready`, `restarting`, `stopped` or `unavailable`.
    #[cfg_attr(test, serde(deserialize_with = "crate::leak::str"))]
    pub state: crate::Fixed,
    pub accelerator: Option<Accelerator>,
    /// llama.cpp device name once ready.
    pub device: Option<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub struct HookView {
    /// `installed`, `reinstalled`, `unavailable` or `stopped`.
    #[cfg_attr(test, serde(deserialize_with = "crate::leak::str"))]
    pub state: crate::Fixed,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub struct FieldView {
    pub app: String,
    pub domain: Option<String>,
    /// `uia`, `msaa`, `gui_thread_info` or `none`.
    #[cfg_attr(test, serde(deserialize_with = "crate::leak::str"))]
    pub level: crate::Fixed,
    pub caret_known: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub struct SuggestionTimes {
    /// Since the suggestion appeared.
    pub age_ms: u64,
    /// From the request to the suggestion.
    pub latency_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub struct InputFailure {
    /// `insert`, `send_key` or `replace`.
    #[cfg_attr(test, serde(deserialize_with = "crate::leak::str"))]
    pub action: crate::Fixed,
    pub error: String,
    pub age_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub struct Accessibility {
    pub app: String,
    pub setup_needed: bool,
    pub accessibility_off: bool,
}

/// What the diagnostics screen shows about the loop.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub struct Diagnostics {
    pub loop_state: LoopState,
    pub loop_problem: Option<String>,
    pub engine: Option<EngineView>,
    pub hook: Option<HookView>,
    /// Input to the field with our draft is held because the draft's cleanup is unconfirmed; the
    /// keyboard hook state in `hook` is not changed by it.
    pub input_withheld: bool,
    pub field: Option<FieldView>,
    /// The loop told whether the focused field has suggestions.
    pub silence_known: bool,
    /// Why the focused field has no suggestion, in the language asked for; `None` with `silence_known`: suggestions are on.
    pub silence: Option<String>,
    pub last_suggestion: Option<SuggestionTimes>,
    pub input_failed: Option<InputFailure>,
    pub accessibility: Option<Accessibility>,
    pub store: Option<StoreView>,
    /// Why the screen text was last not recognized.
    pub screen_problem: Option<ScreenProblem>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub struct ScreenProblem {
    pub reason: String,
    pub age_ms: u64,
}

/// The events of one loop folded: the latest of each kind.
#[derive(Debug, Default)]
struct Folded {
    engine: Option<EngineView>,
    hook: Option<HookView>,
    input_withheld: bool,
    field: Option<FieldView>,
    silence: Option<Option<Silence>>,
    shown: Option<(Instant, u64)>,
    failed: Option<(Instant, &'static str, String)>,
    accessibility: Option<Accessibility>,
    store: Option<StoreView>,
    screen: Option<(Instant, String)>,
}

fn level_name(level: Level) -> &'static str {
    match level {
        Level::Uia => "uia",
        Level::Msaa => "msaa",
        Level::GetGuiThreadInfo => "gui_thread_info",
        Level::None => "none",
    }
}

impl Folded {
    fn fold(&mut self, e: RuntimeEvent, at: Instant) {
        match e {
            RuntimeEvent::Engine(EngineStatus::Unavailable(reason)) => {
                self.engine = Some(EngineView { state: "unavailable", reason: Some(reason), ..EngineView::default() });
            }
            RuntimeEvent::Engine(EngineStatus::State(s)) => {
                self.engine = Some(match s {
                    EngineState::Starting { accelerator, .. } => EngineView { state: "starting", accelerator: Some(accelerator), ..EngineView::default() },
                    EngineState::Ready { accelerator, info, .. } => EngineView { state: "ready", accelerator: Some(accelerator), device: Some(info.device), reason: None },
                    EngineState::Restarting { accelerator, reason, .. } => EngineView { state: "restarting", accelerator: Some(accelerator), device: None, reason: Some(reason) },
                    EngineState::Stopped { reason } => EngineView { state: "stopped", reason: Some(reason), ..EngineView::default() },
                });
            }
            RuntimeEvent::Hook(h) => {
                // a hook thread that started anew or stopped holds no barrier episode of the old one; a new thread
                // reports a lasting unconfirmed cleanup itself right after Installed. Reinstalled is the same thread.
                if matches!(h, HookState::Installed | HookState::Stopped) {
                    self.input_withheld = false;
                }
                self.hook = Some(match h {
                    HookState::Installed => HookView { state: "installed", reason: None },
                    HookState::Reinstalled { reason, .. } => HookView { state: "reinstalled", reason: Some(reason) },
                    HookState::Unavailable { reason } => HookView { state: "unavailable", reason: Some(reason) },
                    HookState::Stopped => HookView { state: "stopped", reason: None },
                });
            }
            // a one-off undelivered input: the hook stays installed, its state is not touched
            RuntimeEvent::HookNotice(_) => {}
            // a Rewrite key left to the application changes no state, the log says why
            RuntimeEvent::RewriteKeyPassed(..) => {}
            // the barrier has its own state; the hook state is not touched
            RuntimeEvent::InputBarrier(b) => self.input_withheld = b == BarrierState::CleanupUnconfirmed,
            RuntimeEvent::Silence(s) => self.silence = Some(s),
            RuntimeEvent::Field(f) => {
                self.field = Some(FieldView { app: f.app, domain: f.domain, level: level_name(f.level), caret_known: f.caret_known });
            }
            RuntimeEvent::SuggestionShown { latency_ms, .. } => self.shown = Some((at, latency_ms)),
            RuntimeEvent::InputFailed { action, error } => {
                let action = match action {
                    InputAction::Insert => "insert",
                    InputAction::SendKey => "send_key",
                    InputAction::Replace => "replace",
                };
                self.failed = Some((at, action, error.to_string()));
            }
            RuntimeEvent::AccessibilitySetup { app, setup_needed, accessibility_off } => {
                self.accessibility = Some(Accessibility { app, setup_needed, accessibility_off });
            }
            // The advice holds as long as the field needs it.
            RuntimeEvent::AccessibilitySetupGone => self.accessibility = None,
            RuntimeEvent::Store(s) => self.store = Some(StoreView::of(&s)),
            RuntimeEvent::ScreenUnavailable { reason } => self.screen = Some((at, reason)),
            // The Rewrite window, the tray icon, the link, Statistics and the application log take these; the
            // diagnostics screen does not.
            RuntimeEvent::Recognizing(_)
            | RuntimeEvent::SuggestionHidden { .. }
            | RuntimeEvent::SuggestionReplaced { .. }
            | RuntimeEvent::ReadingHeld
            | RuntimeEvent::SuggestionMemory { .. }
            | RuntimeEvent::AcceptanceStarted { .. }
            | RuntimeEvent::AcceptanceCancelled { .. }
            | RuntimeEvent::Battery { .. }
            | RuntimeEvent::IconClicked { .. }
            | RuntimeEvent::StripMoved { .. }
            | RuntimeEvent::RewriteStarted { .. }
            | RuntimeEvent::RewriteToken { .. }
            | RuntimeEvent::RewriteRestarted { .. }
            | RuntimeEvent::RewriteDone { .. }
            | RuntimeEvent::RewriteFailed { .. }
            | RuntimeEvent::RewriteReplaced { .. }
            | RuntimeEvent::RewriteRefused { .. }
            | RuntimeEvent::RewriteCancelled
            | RuntimeEvent::RewriteClosed { .. }
            | RuntimeEvent::RewriteKey(_)
            | RuntimeEvent::NativePreview(_)
            | RuntimeEvent::Completed { .. } => {}
        }
    }

    fn view(&self, lang: Language, now: Instant) -> Diagnostics {
        let age = |t: Instant| now.saturating_duration_since(t).as_millis() as u64;
        Diagnostics {
            loop_state: LoopState::Running,
            loop_problem: None,
            engine: self.engine.clone(),
            hook: self.hook.clone(),
            input_withheld: self.input_withheld,
            field: self.field.clone(),
            silence_known: self.silence.is_some(),
            silence: self.silence.flatten().map(|s| if lang == Language::Ru { s.label_ru() } else { s.label_en() }.to_string()),
            last_suggestion: self.shown.map(|(t, latency_ms)| SuggestionTimes { age_ms: age(t), latency_ms }),
            input_failed: self.failed.as_ref().map(|(t, action, error)| InputFailure { action, error: error.clone(), age_ms: age(*t) }),
            accessibility: self.accessibility.clone(),
            store: self.store.clone(),
            screen_problem: self.screen.as_ref().map(|(t, reason)| ScreenProblem { reason: reason.clone(), age_ms: age(*t) }),
        }
    }

    /// Screen context was turned off: an old reason no longer describes anything.
    fn forget_screen(&mut self) {
        self.screen = None;
    }
}

/// The catalog model file under the models directory, for paths in tests and logs.
#[cfg(test)]
fn model_file(models: &std::path::Path, id: &str) -> PathBuf {
    models.join(catalog::model(id).map_or(id, |m| m.hf_file))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use writepilot_core::catalog::PromptFormat;
    use writepilot_core::setup::DeviceCheck;
    use writepilot_runtime::FieldStatus;

    use super::*;

    fn hardware() -> Hardware {
        serde_json::from_value(serde_json::json!({
            "cpu": {"name": "AMD Ryzen 9", "physical_cores": 16, "performance_cores": null, "logical_processors": 32},
            "memory": {"total_bytes": 34_359_738_368u64, "available_bytes": 20_000_000_000u64},
            "gpus": [{"name": "NVIDIA GeForce RTX 5080", "vendor": "Nvidia", "kind": "Discrete", "dedicated_memory_bytes": 17_179_869_184u64,
                      "shared_memory_bytes": 0, "driver_version": "32.0", "luid": 77, "dedicated_used_bytes": null}],
            "power": "Ac"
        }))
        .unwrap()
    }

    fn check(device: Device, llama: &str, candidates: &[&str]) -> DeviceCheck {
        DeviceCheck {
            device,
            llama_device: Some(llama.into()),
            description: None,
            budget_bytes: 8 << 30,
            system_used_bytes: None,
            candidates: candidates.iter().map(|s| s.to_string()).collect(),
            on_disk: Vec::new(),
            skipped: None,
        }
    }

    fn bundle(accelerator: Accelerator, lib: &str, failure: Option<&str>) -> BundleProbe {
        BundleProbe { accelerator, lib: PathBuf::from(lib), cudart: None, devices: Vec::new(), failure: failure.map(str::to_string) }
    }

    fn cuda_choice(model: &str, cpu_candidates: &[&str]) -> Chosen {
        let gpu = Device { accelerator: Accelerator::Cuda, gpu: Some(0) };
        Chosen {
            hardware: hardware(),
            bundles: vec![bundle(Accelerator::Cuda, r"C:\wp\libs\cuda", None), bundle(Accelerator::Cpu, r"C:\wp\libs\cpu", None)],
            decision: Decision {
                threads: 8,
                checks: vec![check(gpu, "CUDA0", &[model]), check(Device::CPU, "cpu", cpu_candidates)],
                probes: Vec::new(),
                device: Some(gpu),
                accelerator: Some(Accelerator::Cuda),
                llama_device: Some("CUDA0".into()),
                lib: Some(PathBuf::from(r"C:\wp\libs\cuda")),
                cudart: Some(PathBuf::from(r"C:\wp\libs\cudart")),
                model: Some(model.into()),
                keeps_up: true,
                target_p95_ms: 150.0,
                download_first: None,
                download_next: None,
                recommended: None,
                user_choice_problem: None,
                problem: None,
            },
            choice: None,
        }
    }

    fn paths() -> Paths {
        Paths { engine: PathBuf::from(r"C:\wp\writepilot-engine.exe"), models: PathBuf::from(r"C:\data\models"), data: PathBuf::from(r"C:\data\roaming") }
    }

    #[test]
    fn a_card_choice_runs_on_the_card_and_steps_down_to_the_processor() {
        let c = cuda_choice("gemma-4-e2b", &["gemma-4-e2b"]);
        let cfg = engine_config(&c, &paths()).unwrap();
        let m = catalog::model("gemma-4-e2b").unwrap();
        assert_eq!(cfg.model, model_file(&paths().models, "gemma-4-e2b"));
        assert_eq!(cfg.exe, paths().engine);
        assert_eq!(cfg.format, m.prompt_format);
        assert_eq!(cfg.threads, 8);
        assert_eq!(cfg.launches.len(), 2);
        let card = &cfg.launches[0];
        assert_eq!((card.accelerator, card.device.as_str(), card.lib.clone(), card.cudart.clone()), (Accelerator::Cuda, "CUDA0", PathBuf::from(r"C:\wp\libs\cuda"), Some(PathBuf::from(r"C:\wp\libs\cudart"))));
        let vram = card.vram.unwrap();
        assert_eq!((vram.luid, vram.total_bytes, vram.need_bytes), (77, 17_179_869_184, select::memory_need(m, Accelerator::Cuda).bytes + select::VRAM_HEADROOM_BYTES));
        let cpu = &cfg.launches[1];
        assert_eq!((cpu.accelerator, cpu.device.as_str(), cpu.lib.clone(), cpu.cudart.clone(), cpu.vram), (Accelerator::Cpu, "cpu", PathBuf::from(r"C:\wp\libs\cpu"), None, None));
        assert_eq!(cfg.supervisor.ladder, vec![Accelerator::Cuda, Accelerator::Cpu]);
    }

    #[test]
    fn no_processor_step_when_the_model_does_not_fit_there_or_its_bundle_fails() {
        let c = cuda_choice("qwen3-8b", &["gemma-4-e2b"]);
        assert_eq!(engine_config(&c, &paths()).unwrap().launches.len(), 1);
        let mut c = cuda_choice("qwen3-8b", &["qwen3-8b"]);
        c.bundles[1].failure = Some("did not load".into());
        let cfg = engine_config(&c, &paths()).unwrap();
        assert_eq!(cfg.launches.iter().map(|l| l.accelerator).collect::<Vec<_>>(), vec![Accelerator::Cuda]);
        assert_eq!(cfg.supervisor.ladder, vec![Accelerator::Cuda]);
    }

    #[test]
    fn a_processor_choice_has_one_launch_without_video_memory() {
        let mut c = cuda_choice("gemma-3-1b", &["gemma-3-1b"]);
        c.decision.device = Some(Device::CPU);
        c.decision.accelerator = Some(Accelerator::Cpu);
        c.decision.llama_device = Some("cpu".into());
        c.decision.lib = Some(PathBuf::from(r"C:\wp\libs\cpu"));
        c.decision.cudart = None;
        let cfg = engine_config(&c, &paths()).unwrap();
        assert_eq!(cfg.launches.len(), 1);
        assert_eq!((cfg.launches[0].accelerator, cfg.launches[0].vram), (Accelerator::Cpu, None));
    }

    #[test]
    fn the_own_file_is_run_from_its_path() {
        let path = PathBuf::from(r"D:\models\mine.gguf");
        let id = user_file_id(&path, 2_000_000_000);
        let mut c = cuda_choice(&id, &[]);
        c.choice = Some(UserChoice::File { path: path.clone(), size_bytes: 2_000_000_000, prompt_format: PromptFormat::Turn });
        let cfg = engine_config(&c, &paths()).unwrap();
        assert_eq!((cfg.model.clone(), cfg.format), (path.clone(), PromptFormat::Turn));
        assert_eq!(cfg.launches[0].vram.unwrap().need_bytes, user_file_need_bytes(2_000_000_000) + select::VRAM_HEADROOM_BYTES);
        // The file of the settings changed since the choice: not run.
        c.choice = Some(UserChoice::File { path, size_bytes: 1, prompt_format: PromptFormat::Turn });
        assert!(engine_config(&c, &paths()).unwrap_err().contains("neither in the catalog"));
    }

    #[test]
    fn no_configuration_without_a_model_or_a_device() {
        let mut c = cuda_choice("gemma-4-e2b", &[]);
        c.decision.model = None;
        c.decision.problem = Some("no usable processor bundle".into());
        assert_eq!(engine_config(&c, &paths()).unwrap_err(), "no usable processor bundle");
        let mut c = cuda_choice("gemma-4-e2b", &[]);
        c.decision.device = None;
        assert!(engine_config(&c, &paths()).unwrap_err().contains("names no device"));
    }

    #[test]
    fn the_loop_takes_the_suggestion_settings_of_the_file() {
        let mut s = Settings::default();
        s.suggest.trailing_space = true;
        s.suggest.instructions = "Short sentences.".into();
        s.clipboard_context = true;
        s.cloud.choose_cloud(writepilot_core::cloud::Provider::OpenAi, "", "gpt-model", PathBuf::from(r"D:\keys\openai.txt"));
        let r = runtime_settings(&s, 240);
        assert_eq!(r.suggest, s.suggest);
        assert_eq!(r.context, Context::default());
        assert_eq!((r.sources.screen, r.sources.clipboard), (false, true));
        assert_eq!(r.cloud, s.cloud);
        assert_eq!(r.utc_offset_min, 240);
    }

    #[test]
    fn events_fold_into_the_diagnostics() {
        let t0 = Instant::now();
        let mut f = Folded::default();
        f.fold(RuntimeEvent::Engine(EngineStatus::Unavailable("no model installed".into())), t0);
        f.fold(RuntimeEvent::Hook(HookState::Unavailable { reason: "denied".into() }), t0);
        f.fold(RuntimeEvent::Hook(HookState::Installed), t0);
        f.fold(RuntimeEvent::Field(FieldStatus { app: "winword.exe".into(), domain: None, level: Level::Msaa, caret_known: true }), t0);
        f.fold(RuntimeEvent::Silence(Some(Silence::SmallField)), t0);
        f.fold(RuntimeEvent::SuggestionShown { at_ms: 5, latency_ms: 87 }, t0);
        let d = f.view(Language::Ru, t0 + Duration::from_millis(1500));
        assert_eq!(d.engine, Some(EngineView { state: "unavailable", accelerator: None, device: None, reason: Some("no model installed".into()) }));
        assert_eq!(d.hook, Some(HookView { state: "installed", reason: None }));
        assert_eq!(d.field, Some(FieldView { app: "winword.exe".into(), domain: None, level: "msaa", caret_known: true }));
        assert_eq!((d.silence_known, d.silence.as_deref()), (true, Some("маленькое поле")));
        assert_eq!(d.last_suggestion, Some(SuggestionTimes { age_ms: 1500, latency_ms: 87 }));
        assert_eq!(f.view(Language::En, t0).silence.as_deref(), Some("small field"));
        // Suggestions are on again: known, no reason.
        f.fold(RuntimeEvent::Silence(None), t0);
        let d = f.view(Language::En, t0);
        assert_eq!((d.silence_known, d.silence), (true, None));
        f.fold(RuntimeEvent::InputFailed { action: InputAction::Insert, error: writepilot_runtime::InputError::TargetCheckTimedOut }, t0);
        assert_eq!(f.view(Language::En, t0).input_failed.map(|i| i.action), Some("insert"));
    }

    #[test]
    fn the_store_the_screen_and_the_accessibility_advice_reach_the_diagnostics() {
        let t0 = Instant::now();
        let mut f = Folded::default();
        f.fold(RuntimeEvent::Store(StoreStatus::Unavailable("the key does not open the database".into())), t0);
        f.fold(RuntimeEvent::ScreenUnavailable { reason: "no recognizer language".into() }, t0);
        f.fold(RuntimeEvent::AccessibilitySetup { app: "code.exe".into(), setup_needed: true, accessibility_off: false }, t0);
        let d = f.view(Language::En, t0 + Duration::from_millis(700));
        assert_eq!(d.store, Some(StoreView { state: "unavailable", reason: Some("the key does not open the database".into()) }));
        assert_eq!(d.screen_problem, Some(ScreenProblem { reason: "no recognizer language".into(), age_ms: 700 }));
        assert_eq!(d.accessibility, Some(Accessibility { app: "code.exe".into(), setup_needed: true, accessibility_off: false }));
        // Delete All made a new database; the field no longer needs accessibility; screen context turned off
        f.fold(RuntimeEvent::Store(StoreStatus::Ready), t0);
        f.fold(RuntimeEvent::AccessibilitySetupGone, t0);
        f.forget_screen();
        let d = f.view(Language::En, t0);
        assert_eq!(d.store, Some(StoreView { state: "ready", reason: None }));
        assert_eq!((d.accessibility, d.screen_problem), (None, None));
    }

    #[test]
    fn the_model_that_ran_is_kept_by_its_source_for_the_next_start() {
        let c = cuda_choice("gemma-3-1b", &[]);
        assert_eq!(chosen_source(&c), Some(ModelSource::Catalog { id: "gemma-3-1b".into() }));
        let path = PathBuf::from(r"D:\models\mine.gguf");
        let mut own = cuda_choice(&user_file_id(&path, 5), &[]);
        own.choice = Some(UserChoice::File { path: path.clone(), size_bytes: 5, prompt_format: writepilot_core::catalog::PromptFormat::Turn });
        assert_eq!(chosen_source(&own), Some(ModelSource::UserFile { path }));
        let mut none = cuda_choice("gemma-3-1b", &[]);
        none.decision.model = None;
        assert_eq!(chosen_source(&none), None);
        let dir = std::env::temp_dir().join(format!("wp-ready-model-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(saved_ready_model(&dir), None);
        save_ready_model(&dir, &ModelSource::Catalog { id: "qwen3-1.7b".into() }).unwrap();
        assert_eq!(saved_ready_model(&dir), Some(ModelSource::Catalog { id: "qwen3-1.7b".into() }));
        std::fs::write(dir.join(READY_MODEL_FILE), b"not json").unwrap();
        assert_eq!(saved_ready_model(&dir), None, "a damaged file names no model");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_choice_in_progress_stops_the_loop_until_it_is_made() {
        let link = Link::new(paths(), &Settings::default(), 0, |_| {});
        link.chosen(cuda_choice("gemma-4-e2b", &[]));
        link.model_ready();
        assert_eq!(link.diagnostics(Language::En).loop_state, LoopState::NotStarted);
        link.pause_for_choice();
        assert_eq!(link.diagnostics(Language::En).loop_state, LoopState::NoModel);
        assert!(link.has_ready_choice(), "the ready choice is kept for a download of the next one");
    }

    #[test]
    fn the_loop_waits_for_the_model_and_tells_why() {
        let link = Link::new(paths(), &Settings::default(), 0, |_| {});
        assert_eq!(link.diagnostics(Language::En).loop_state, LoopState::NoModel);
        link.chosen(cuda_choice("gemma-4-e2b", &[]));
        assert_eq!(link.diagnostics(Language::En).loop_state, LoopState::NoModel);
        link.model_ready();
        // Ready, but no suggestion window is attached in this build.
        assert_eq!(link.diagnostics(Language::En).loop_state, LoopState::NotStarted);
        let mut broken = cuda_choice("gemma-4-e2b", &[]);
        broken.decision.device = None;
        link.chosen(broken);
        link.model_ready();
        let d = link.diagnostics(Language::En);
        assert_eq!(d.loop_state, LoopState::EngineConfig);
        assert!(d.loop_problem.unwrap().contains("names no device"));
        // A new choice in progress: back to waiting for the model.
        link.chosen(cuda_choice("gemma-4-e2b", &[]));
        let d = link.diagnostics(Language::En);
        assert_eq!((d.loop_state, d.loop_problem), (LoopState::NoModel, None));
    }

    #[test]
    fn rewrite_events_reach_the_window_by_the_table_of_decision_0017() {
        use writepilot_core::rewrite_view::Refusal;
        let caret = Rect { x: 300, y: 200, w: 2, h: 20 };
        let field = Rect { x: 100, y: 180, w: 600, h: 60 };
        let started = |caret: Option<Rect>, field: Option<Rect>| RuntimeEvent::RewriteStarted { session_id: 1, text: "fix me".into(), word_selected: false, spelling_language: Default::default(), caret, field, dpi: 96 };
        assert_eq!(to_window(&started(Some(caret), Some(field))), Some(ToWindow::Event(WindowEvent::Started { session_id: 1, text: "fix me".into(), word_selected: false, spelling_language: Default::default(), selection: caret })));
        assert_eq!(
            to_window(&started(None, Some(field))),
            Some(ToWindow::Event(WindowEvent::Started { session_id: 1, text: "fix me".into(), word_selected: false, spelling_language: Default::default(), selection: field })),
            "the field when the caret is unknown"
        );
        assert_eq!(to_window(&RuntimeEvent::RewriteToken { text: "Fix ".into() }), Some(ToWindow::Event(WindowEvent::Token("Fix ".into()))));
        assert_eq!(to_window(&RuntimeEvent::RewriteDone { text: "Fix me.".into() }), Some(ToWindow::Event(WindowEvent::Finished)));
        assert_eq!(
            to_window(&RuntimeEvent::RewriteFailed { reason: "engine stopped".into() }),
            Some(ToWindow::Event(WindowEvent::Failed { message: "engine stopped".into() }))
        );
        assert_eq!(to_window(&RuntimeEvent::RewriteReplaced { text: "Fix me.".into() }), Some(ToWindow::Event(WindowEvent::Replaced)));
        let refused = RuntimeEvent::RewriteRefused { reason: "the text changed".into(), kind: Refusal::FieldChanged, variant: "Fix me.".into(), partial: None };
        assert_eq!(to_window(&refused), Some(ToWindow::Event(WindowEvent::Refused { reason: Refusal::FieldChanged })));
        assert_eq!(to_window(&RuntimeEvent::RewriteRestarted { session_id: 1, revision: 2 }), Some(ToWindow::Restart { session_id: 1, revision: 2 }));
        assert_eq!(to_window(&RuntimeEvent::RewriteCancelled), Some(ToWindow::Close));
        assert_eq!(to_window(&RuntimeEvent::RewriteClosed { session_id: 7 }), Some(ToWindow::CloseSession(7)));
        assert_eq!(to_window(&RuntimeEvent::SuggestionShown { at_ms: 1, latency_ms: 2 }), None);
    }

    #[test]
    fn the_log_says_why_the_engine_stopped_and_when_it_tries_again() {
        let shown = std::cell::Cell::new(false);
        let reason = "engine worker exited; 3 failures within 60 s on Cpu, no slower accelerator left; next start attempt in 5 min";
        let stopped = RuntimeEvent::Engine(EngineStatus::State(EngineState::Stopped { reason: reason.into() }));
        assert_eq!(log_line(&stopped, &shown), Some(serde_json::json!({"event":"runtime","engine":"stopped","reason":reason})));
        let unavailable = RuntimeEvent::Engine(EngineStatus::Unavailable("no model installed".into()));
        assert_eq!(log_line(&unavailable, &shown), Some(serde_json::json!({"event":"runtime","engine":"unavailable","reason":"no model installed"})));
    }

    #[test]
    fn the_log_names_every_worker_start_with_its_accelerator_generation_and_pid() {
        let shown = std::cell::Cell::new(false);
        let starting = RuntimeEvent::Engine(EngineStatus::State(EngineState::Starting { accelerator: Accelerator::Cuda, generation: 1 }));
        assert_eq!(
            log_line(&starting, &shown),
            Some(serde_json::json!({"event":"runtime","engine":"starting","accelerator":"Cuda","generation":1}))
        );
        let restarting = RuntimeEvent::Engine(EngineStatus::State(EngineState::Restarting {
            accelerator: Accelerator::Vulkan,
            generation: 2,
            reason: "switching to Vulkan".into(),
        }));
        assert_eq!(
            log_line(&restarting, &shown),
            Some(serde_json::json!({"event":"runtime","engine":"restarting","accelerator":"Vulkan","generation":2,"reason":"switching to Vulkan"}))
        );
    }

    #[test]
    fn suggestion_memory_reports_only_numeric_entry_and_restore_state() {
        let event = RuntimeEvent::SuggestionMemory { entry: 17, restored: true };
        let shown = std::cell::Cell::new(false);
        assert_eq!(log_line(&event, &shown), Some(serde_json::json!({"event":"runtime","suggestion_memory":17,"restored":true})));
        assert_eq!(to_window(&event), None);
    }

    #[test]
    fn the_log_gets_states_and_lengths_but_no_text_and_one_suggestion() {
        use writepilot_core::rewrite_view::Refusal;
        let shown = std::cell::Cell::new(false);
        let started = RuntimeEvent::RewriteStarted { session_id: 1, text: "secret words".into(), word_selected: false, spelling_language: Default::default(), caret: None, field: None, dpi: 96 };
        let line = log_line(&started, &shown).unwrap().to_string();
        assert!(!line.contains("secret"), "{line}");
        assert!(line.contains("\"chars\":12"), "{line}");
        let done = log_line(&RuntimeEvent::RewriteDone { text: "private variant".into() }, &shown).unwrap().to_string();
        assert!(!done.contains("private"), "{done}");
        let shown_event = RuntimeEvent::SuggestionShown { at_ms: 1, latency_ms: 87 };
        assert_eq!(log_line(&shown_event, &shown).unwrap()["latency_ms"], 87);
        assert_eq!(log_line(&shown_event, &shown), None, "only the first suggestion goes to the log");
        let field = RuntimeEvent::Field(FieldStatus { app: "notepad.exe".into(), domain: None, level: Level::Uia, caret_known: true });
        assert_eq!(log_line(&field, &shown), None, "the field itself is not logged");
        assert!(log_line(&shown_event, &shown).is_some(), "the first one in another field is");
        let failed = RuntimeEvent::RewriteFailed { reason: "Could not connect to the model. Check the URL and the network.".into() };
        let failed = log_line(&failed, &shown).unwrap();
        assert_eq!(failed["reason"], "Could not connect to the model. Check the URL and the network.");
        assert!(!failed.to_string().contains("secret"), "{failed}");
        let refused = RuntimeEvent::RewriteRefused {
            reason: "UI Automation did not return one selection range".into(),
            kind: Refusal::FieldUnavailable,
            variant: "secret variant".into(),
            partial: Some("secret part".into()),
        };
        let refused = log_line(&refused, &shown).unwrap();
        assert_eq!(refused["reason"], "UI Automation did not return one selection range", "{refused}");
        assert_eq!(refused["kind"], "field_unavailable", "{refused}");
        assert!(!refused.to_string().contains("secret"), "{refused}");
        let brief = RuntimeEvent::SuggestionHidden { shown_ms: 40, reason: writepilot_runtime::HideReason::Rejected };
        assert_eq!(
            log_line(&brief, &shown).unwrap().to_string(),
            r#"{"event":"runtime","shown_ms":40,"suggestion_hidden":"Rejected"}"#
        );
        let long = RuntimeEvent::SuggestionHidden { shown_ms: 500, reason: writepilot_runtime::HideReason::TextChanged };
        assert_eq!(log_line(&long, &shown), None, "a suggestion on screen for half a second is ordinary");
        let replaced = RuntimeEvent::SuggestionReplaced { shown_ms: 90 };
        assert_eq!(log_line(&replaced, &shown).unwrap().to_string(), r#"{"event":"runtime","shown_ms":90,"suggestion_replaced":true}"#);
        assert_eq!(log_line(&RuntimeEvent::SuggestionReplaced { shown_ms: 900 }, &shown), None);
        assert_eq!(log_line(&RuntimeEvent::ReadingHeld, &shown).unwrap().to_string(), r#"{"event":"runtime","reading_held":true}"#);
        let input = RuntimeEvent::InputFailed { action: InputAction::Insert, error: writepilot_runtime::InputError::TargetCheckTimedOut };
        let input = log_line(&input, &shown).unwrap();
        assert_eq!(input["input_failed"], "Insert");
        assert_eq!(input["error"], "target identity check timed out");
        assert_eq!(input["kind"], "TargetCheckTimedOut");
        assert_eq!(log_line(&RuntimeEvent::Completed { at_ms: 1, exe: "notepad".into(), domain: None, text: "typed".into() }, &shown), None);
    }

    #[test]
    fn hook_notices_leave_the_hook_state_alone() {
        let t0 = Instant::now();
        let mut f = Folded::default();
        f.fold(RuntimeEvent::Hook(HookState::Installed), t0);
        for _ in 0..7 {
            f.fold(RuntimeEvent::HookNotice(writepilot_runtime::HookNotice::DelayedKeyTargetChanged), t0);
        }
        assert_eq!(f.view(Language::Ru, t0).hook, Some(HookView { state: "installed", reason: None }));

        let mut f = Folded::default();
        f.fold(RuntimeEvent::Hook(HookState::Unavailable { reason: "denied".into() }), t0);
        f.fold(RuntimeEvent::HookNotice(writepilot_runtime::HookNotice::DelayedKeyTargetChanged), t0);
        assert_eq!(f.view(Language::Ru, t0).hook, Some(HookView { state: "unavailable", reason: Some("denied".into()) }));
    }

    #[test]
    fn an_unconfirmed_cleanup_holds_input_without_touching_the_hook_state() {
        let t0 = Instant::now();
        let mut f = Folded::default();
        f.fold(RuntimeEvent::Hook(HookState::Installed), t0);
        assert!(!f.view(Language::Ru, t0).input_withheld);
        f.fold(RuntimeEvent::InputBarrier(BarrierState::CleanupUnconfirmed), t0);
        let view = f.view(Language::Ru, t0);
        assert_eq!(view.hook, Some(HookView { state: "installed", reason: None }));
        assert!(view.input_withheld);
        f.fold(RuntimeEvent::InputBarrier(BarrierState::Clear), t0);
        let view = f.view(Language::Ru, t0);
        assert_eq!(view.hook, Some(HookView { state: "installed", reason: None }));
        assert!(!view.input_withheld);
    }

    #[test]
    fn a_restarted_or_stopped_hook_drops_the_held_input_but_a_reinstall_keeps_it() {
        let t0 = Instant::now();
        let mut f = Folded::default();
        f.fold(RuntimeEvent::Hook(HookState::Installed), t0);
        f.fold(RuntimeEvent::InputBarrier(BarrierState::CleanupUnconfirmed), t0);
        f.fold(RuntimeEvent::Hook(HookState::Reinstalled { reason: "timeout".into(), duration_ms: 3, probe: None }), t0);
        assert!(f.view(Language::Ru, t0).input_withheld);
        f.fold(RuntimeEvent::Hook(HookState::Stopped), t0);
        assert!(!f.view(Language::Ru, t0).input_withheld);
        f.fold(RuntimeEvent::InputBarrier(BarrierState::CleanupUnconfirmed), t0);
        f.fold(RuntimeEvent::Hook(HookState::Installed), t0);
        assert!(!f.view(Language::Ru, t0).input_withheld);
    }

    #[test]
    fn input_barrier_log_line_has_only_the_closed_code() {
        let shown = std::cell::Cell::new(false);
        assert_eq!(
            log_line(&RuntimeEvent::InputBarrier(BarrierState::CleanupUnconfirmed), &shown).unwrap().to_string(),
            r#"{"event":"runtime","input_barrier":"cleanup_unconfirmed"}"#
        );
        assert_eq!(
            log_line(&RuntimeEvent::InputBarrier(BarrierState::Clear), &shown).unwrap().to_string(),
            r#"{"event":"runtime","input_barrier":"clear"}"#
        );
    }

    #[test]
    fn every_input_barrier_code_survives_the_report_filter() {
        let shown = std::cell::Cell::new(false);
        for state in BarrierState::ALL {
            let line = log_line(&RuntimeEvent::InputBarrier(state), &shown).unwrap();
            let clean = writepilot_core::telemetry::event(&line).expect("a runtime line is reportable");
            assert_eq!(clean["input_barrier"], state.code(), "{state:?} is missing from the report labels");
        }
    }

    #[test]
    fn hook_notice_log_line_has_only_the_closed_code() {
        let shown = std::cell::Cell::new(false);
        let event = RuntimeEvent::HookNotice(writepilot_runtime::HookNotice::DelayedKeyTargetChanged);
        assert_eq!(log_line(&event, &shown).unwrap().to_string(), r#"{"event":"runtime","hook_notice":"delayed_key_target_changed"}"#);
    }

    #[test]
    fn a_passed_rewrite_key_is_logged_with_its_closed_reason() {
        let shown = std::cell::Cell::new(false);
        for reason in writepilot_core::keys::RewritePass::ALL {
            if reason == writepilot_core::keys::RewritePass::Unreadable { continue; }
            let line = log_line(&RuntimeEvent::RewriteKeyPassed(reason, None, None), &shown).unwrap();
            assert_eq!(line.to_string(), format!(r#"{{"event":"runtime","rewrite_passed":"{}"}}"#, reason.code()));
            let clean = writepilot_core::telemetry::event(&line).expect("a runtime line is reportable");
            assert_eq!(clean["rewrite_passed"], reason.code(), "{reason:?} is missing from the report labels");
        }
    }

    #[test]
    fn an_unreadable_pass_names_the_reader_branch_in_the_log_only() {
        use writepilot_core::keys::RewritePass::Unreadable;
        use writepilot_runtime::UnreadableReason::TextPatternUnavailable;
        let shown = std::cell::Cell::new(false);
        let line = log_line(&RuntimeEvent::RewriteKeyPassed(Unreadable, Some(TextPatternUnavailable), None), &shown).unwrap();
        assert_eq!(line.to_string(),
            r#"{"event":"runtime","rewrite_passed":"unreadable","unreadable":"text_pattern_unavailable"}"#);
        let clean = writepilot_core::telemetry::event(&line).expect("a runtime line is reportable");
        assert_eq!(clean["rewrite_passed"], "unreadable");
        assert!(clean.get("unreadable").is_none(), "the reader code stays out of the report: {clean}");
        let line = log_line(&RuntimeEvent::RewriteKeyPassed(Unreadable, None, None), &shown).unwrap();
        assert_eq!(line.to_string(), r#"{"event":"runtime","rewrite_passed":"unreadable","unreadable":"not_recorded"}"#);
    }

    #[test]
    fn what_the_reader_saw_of_a_no_text_field_element_stays_in_the_local_log() {
        use writepilot_core::keys::RewritePass::Unreadable;
        use writepilot_runtime::{NoTextFieldDetails, UnreadableReason::NoTextField};
        let shown = std::cell::Cell::new(false);
        let element = NoTextFieldDetails {
            control_type: Some(50_033), has_text_pattern: false, has_value_pattern: true, matches_current_focus: None,
        };
        let line = log_line(&RuntimeEvent::RewriteKeyPassed(Unreadable, Some(NoTextField), Some(element)), &shown).unwrap();
        assert_eq!(line, serde_json::json!({
            "event":"runtime", "rewrite_passed":"unreadable", "unreadable":"no_text_field",
            "unreadable_control_type":50033, "unreadable_text_pattern":false, "unreadable_value_pattern":true,
            "unreadable_focus_match":null,
        }));
        let clean = writepilot_core::telemetry::event(&line).expect("a runtime line is reportable");
        assert_eq!(clean["rewrite_passed"], "unreadable");
        for key in ["unreadable", "unreadable_control_type", "unreadable_text_pattern", "unreadable_value_pattern",
            "unreadable_focus_match"] {
            assert!(clean.get(key).is_none(), "{key} stays out of the report: {clean}");
        }
    }

    #[test]
    fn every_hook_notice_code_survives_the_report_filter() {
        let shown = std::cell::Cell::new(false);
        for notice in writepilot_runtime::HookNotice::ALL {
            let line = log_line(&RuntimeEvent::HookNotice(notice), &shown).unwrap();
            let clean = writepilot_core::telemetry::event(&line).expect("a runtime line is reportable");
            assert_eq!(clean["hook_notice"], notice.code(), "{notice:?} is missing from the report labels");
        }
    }

    #[test]
    fn hook_recovery_log_has_aggregate_counts_but_no_freeform_reason() {
        let shown = std::cell::Cell::new(false);
        let event = RuntimeEvent::Hook(HookState::Reinstalled {
            reason: "private text must not be logged".into(), duration_ms: 4,
            probe: Some(writepilot_runtime::HookProbeDiagnostics {
                at_ms: 123, installed: true, sent: 2, error: 0, send_ms: 5,
                arrived: 0, callbacks: 3, callbacks_total: 18,
            }),
        });
        assert_eq!(log_line(&event, &shown), Some(serde_json::json!({
            "event":"runtime", "hook":"reinstalled", "hook_probe_at_ms":123,
            "hook_probe_installed":true, "hook_probe_sent":2, "hook_probe_error":0,
            "hook_probe_send_ms":5, "hook_probe_arrived":0,
            "hook_callbacks":3, "hook_callbacks_total":18,
        })));
        let no_sample = RuntimeEvent::Hook(HookState::Reinstalled {
            reason: "also private".into(), duration_ms: 4, probe: None,
        });
        assert_eq!(log_line(&no_sample, &shown), Some(serde_json::json!({
            "event":"runtime", "hook":"reinstalled",
        })));
    }

    #[test]
    fn acceptance_cancellation_log_contains_only_closed_reason_and_numeric_metadata() {
        let shown = std::cell::Cell::new(false);
        let event = RuntimeEvent::AcceptanceCancelled {
            id: 7, at_ms: 123, replay_requested: true,
            reason: writepilot_runtime::AcceptanceCancelReason::ReadingContextChanged {
                before_changed: true, after_changed: false, selection_present: false,
                composing: false, unreadable: false, read_only: false,
            },
        };
        let line = log_line(&event, &shown).unwrap();
        assert_eq!(line, serde_json::json!({"event":"runtime", "acceptance_cancelled":7,
            "at_ms":123, "replay_requested":true,
            "acceptance_cancel_reason":"reading_context_changed", "acceptance_context_bits":1,
            "reason":"ReadingContextChanged { before_changed: true, after_changed: false, selection_present: false, composing: false, unreadable: false, read_only: false }"}));
        assert_eq!(log_line(&RuntimeEvent::AcceptanceStarted { id: 7, at_ms: 100, deadline_ms: 1600 }, &shown), None);
    }
}
