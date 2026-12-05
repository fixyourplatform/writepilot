//! The first run: the order in which the application gets a model ready, and
//! the one state that the wizard window and the tray icon both show.
//!
//! Order: hardware → missing llama.cpp bundles → probe of the bundles → choice ([`Decision::download_first`] when no
//! model is on disk) → model download ([`crate::fetch`]) → choice with the speed probe → when the model does not keep
//! up with typing, download [`Decision::download_next`] and choose again. The user may choose any of the nine catalog
//! models or an own `.gguf` at any moment ([`Control::choose`]): a running download is cancelled and the order starts
//! again with that choice.
//!
//! Everything the machine does goes through [`Actions`] (hardware detection, files on disk, downloads, bundle probes,
//! the choice of `setup::decide` with the engine's speed probe), so the order is tested here with fake actions.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::catalog::{CatalogModel, MODELS, ModelGroup, ModelSource, PromptFormat, library_bundle};
use crate::fetch::{FetchError, FetchEvent, Item, Layout, needed_bundles};
use crate::hardware::Hardware;
use crate::recommend::{DiskShort, disk_need, fits_disk, lighter_that_fits};
use crate::select::{self, Accelerator, Device};
use crate::settings::Language;
use crate::setup::{BundleProbe, Decision, DeviceCheck, FIRST_MODEL_LADDER, SpeedCache, UserChoice, speed_key, user_file_id, user_file_need_bytes};

/// A model keeps up with typing when the worst 5 % of the time to the first word on this machine is at most this.
pub const TARGET_P95_MS: f64 = 150.0;

/// Download speed is measured over this much of the latest progress.
pub const RATE_WINDOW: Duration = Duration::from_secs(5);

/// Choices in one run at most: the first model, then each step down the ladder of four; more means a loop.
const MAX_ROUNDS: usize = 8;

/// What the machine does for the first run.
pub trait Actions {
    fn hardware(&mut self) -> Result<Hardware, String>;
    /// Whether the item is on disk and verified ([`Item::is_ready`] in the application).
    fn is_ready(&mut self, item: &Item) -> bool;
    /// [`crate::fetch::fetch`] with the network transport in the application.
    fn fetch(&mut self, items: &[Item], cancel: &AtomicBool, events: &mut dyn FnMut(FetchEvent)) -> Result<(), FetchError>;
    /// Probes of the bundles on disk; an error when they cannot be probed at all (no engine executable).
    fn probe_bundles(&mut self) -> Result<Vec<BundleProbe>, String>;
    /// `setup::decide` with the speed probe of the engine and the speed cache on disk (saved afterwards).
    fn choose(&mut self, hw: &Hardware, bundles: &[BundleProbe], models: &[(&'static CatalogModel, PathBuf)], choice: Option<&UserChoice>) -> Result<Decision, String>;
    /// The speed cache as it is on disk now.
    fn speed_cache(&mut self) -> SpeedCache;
    /// Seconds since the Unix epoch (age of cached speed results).
    fn unix_now(&mut self) -> u64;
    /// Free bytes on the disk of `dir` for this user; `None` when Windows does not tell (the download then goes on).
    fn disk_free(&mut self, dir: &Path) -> Option<u64>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Hardware,
    /// Missing bundles are downloaded and the bundles are probed.
    Libraries,
    /// The choice while no model of it is on disk yet.
    Choice,
    /// A model is downloaded.
    Download,
    /// The choice with speed probes of the models on disk.
    SpeedProbe,
    /// No model on disk and the user has not asked to download one yet: the model of [`State::pending`] waits for
    /// the button.
    NotDownloaded,
    Ready,
    Error,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    /// The file being downloaded: a model id or a bundle file name.
    pub item: String,
    pub item_received: u64,
    pub item_total: u64,
    /// Over all files of this download that were missing when it began.
    pub all_received: u64,
    pub all_total: u64,
    /// Over the last [`RATE_WINDOW`]; `None` until half a second of progress was seen.
    pub bytes_per_s: Option<f64>,
    pub eta_s: Option<f64>,
    /// The bundle archive is being unpacked.
    pub unpacking: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Retrying {
    pub item: String,
    /// The attempt that failed (1 = the first one).
    pub attempt: u32,
    pub pause_ms: u64,
    pub reason: String,
}

/// One catalog model on this machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelRow {
    pub id: String,
    pub name: String,
    pub group: ModelGroup,
    pub size_bytes: u64,
    pub on_disk: bool,
    pub downloading: bool,
    /// Chosen by the user in the settings.
    pub selected: bool,
    /// The model the choice took.
    pub in_use: bool,
    /// Fits the memory of some usable device with both contexts; `None` before the bundles were probed.
    pub fits: Option<bool>,
    /// Worst 5 % to the first word on the chosen device, from the speed cache.
    pub p95_ms: Option<f64>,
    /// `p95_ms` against [`TARGET_P95_MS`].
    pub keeps_up: Option<bool>,
    /// In the table the recommendation is taken from ([`FIRST_MODEL_LADDER`]): the drop-down of the settings shows it
    /// under «Recommended», with the other models of the recommendation table.
    #[serde(default)]
    pub in_table: bool,
}

/// The user's own `.gguf` file, when it is the choice in the settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OwnFileRow {
    pub id: String,
    pub path: String,
    pub name: String,
    pub size_bytes: u64,
    pub in_use: bool,
    pub fits: Option<bool>,
    pub p95_ms: Option<f64>,
    pub keeps_up: Option<bool>,
}

/// The state the wizard window and the tray icon show (serialized to the frontend as is, see `app/ui/src/state.ts`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub stage: Stage,
    pub hardware: Option<Hardware>,
    /// While a download runs.
    pub progress: Option<Progress>,
    /// The last failed attempt of the running download, until bytes arrive again.
    pub retrying: Option<Retrying>,
    /// The model the choice took: a catalog id or the id of the own file.
    pub model: Option<String>,
    pub model_name: Option<String>,
    pub accelerator: Option<Accelerator>,
    pub keeps_up: Option<bool>,
    /// The lighter model to download because the chosen one does not keep up.
    pub download_next: Option<String>,
    /// The catalog model the program recommends for this machine ([`crate::setup::Decision::recommended`]), also
    /// while the user's choice is another one.
    pub recommended: Option<String>,
    /// A model that did not fit the free disk space and what was taken instead.
    pub disk: Option<DiskShort>,
    /// The model the first download will fetch once the user asks for it (stage `not_downloaded`): the recommended
    /// one, or the lighter one that fits the disk.
    pub pending: Option<String>,
    /// A new recommendation to offer over the old one in use; the application fills it from the settings
    /// ([`crate::recommend::switch_offer`]).
    pub switch_offer: Option<String>,
    /// Why the run stopped (stage `error`) or why nothing could be chosen.
    pub problem: Option<String>,
    /// Why the user's choice is not used (it fits no device, the file is gone).
    pub user_choice_problem: Option<String>,
    pub target_p95_ms: f64,
    pub models: Vec<ModelRow>,
    pub own_file: Option<OwnFileRow>,
    /// Free space of the models folder, for the disk warning of a chosen model that is not downloaded;
    /// `None` when it could not be read.
    #[serde(default)]
    pub disk_free_bytes: Option<u64>,
}

impl State {
    pub fn new() -> State {
        State {
            stage: Stage::Hardware,
            hardware: None,
            progress: None,
            retrying: None,
            model: None,
            model_name: None,
            accelerator: None,
            keeps_up: None,
            download_next: None,
            recommended: None,
            disk: None,
            pending: None,
            switch_offer: None,
            problem: None,
            user_choice_problem: None,
            target_p95_ms: TARGET_P95_MS,
            models: Vec::new(),
            own_file: None,
            disk_free_bytes: None,
        }
    }

    /// Whole percent of the running download (rounded down, 100 only when everything arrived).
    pub fn percent(&self) -> Option<u8> {
        let p = self.progress.as_ref()?;
        if p.all_total == 0 {
            return None;
        }
        Some((p.all_received.min(p.all_total) * 100 / p.all_total) as u8)
    }

    /// The percent for the tray icon: only while files are downloaded.
    pub fn icon_percent(&self) -> Option<u8> {
        matches!(self.stage, Stage::Download | Stage::Libraries).then(|| self.percent()).flatten()
    }
}

impl Default for State {
    fn default() -> Self {
        State::new()
    }
}

/// The status line of the tray menu. `lang` must be resolved (`Language::resolve`); `System` reads as English.
pub fn status_line(state: &State, lang: Language) -> String {
    let pick = |ru_text: String, en_text: String, zh_text: String| match lang {
        Language::Ru => ru_text,
        Language::Zh => zh_text,
        _ => en_text,
    };
    match (state.stage, state.percent()) {
        (Stage::Download, Some(p)) => pick(format!("Загрузка модели: {p} %"), format!("Downloading the model: {p} %"), format!("正在下载模型：{p}%")),
        (Stage::Download, None) => pick("Загрузка модели…".into(), "Downloading the model…".into(), "正在下载模型…".into()),
        (Stage::Libraries, Some(p)) => pick(format!("Загрузка библиотек: {p} %"), format!("Downloading libraries: {p} %"), format!("正在下载运行库：{p}%")),
        (Stage::Libraries, None) => pick("Проверка библиотек…".into(), "Checking libraries…".into(), "正在检查运行库…".into()),
        (Stage::Hardware, _) => pick("Определение компьютера…".into(), "Detecting this computer…".into(), "正在检测硬件…".into()),
        (Stage::Choice, _) => pick("Выбор модели…".into(), "Choosing a model…".into(), "正在选择模型…".into()),
        (Stage::SpeedProbe, _) => pick("Проба скорости модели…".into(), "Measuring the model speed…".into(), "正在测试模型速度…".into()),
        (Stage::Ready, _) => {
            let name = state.model_name.clone().unwrap_or_default();
            match state.keeps_up {
                Some(false) => pick(format!("Модель готова: {name} (не успевает за набором)"), format!("Model ready: {name} (does not keep up with typing)"), format!("模型已就绪：{name}（生成速度低于打字速度）")),
                _ => pick(format!("Модель готова: {name}"), format!("Model ready: {name}"), format!("模型已就绪：{name}")),
            }
        }
        // Says why nothing is completed: the model is not downloaded.
        (Stage::NotDownloaded, _) => pick("WritePilot не может дописывать текст: модель не скачана".into(), "WritePilot can't complete text: the model is not downloaded".into(), "模型尚未下载，WritePilot 暂时无法补全文本。".into()),
        (Stage::Error | Stage::Cancelled, _) => pick("Подсказок нет: модель не загружена".into(), "No suggestions: the model is not loaded".into(), "模型尚未加载，暂时无法提供建议。".into()),
    }
}

/// The tooltip of the tray icon.
pub fn tooltip(state: &State, lang: Language) -> String {
    format!("WritePilot\n{}", status_line(state, lang))
}

/// Download speed over a sliding window of progress samples.
#[derive(Debug, Default, Clone)]
pub struct Rate {
    samples: VecDeque<(Duration, u64)>,
}

impl Rate {
    pub fn reset(&mut self) {
        self.samples.clear();
    }

    /// Adds `bytes` received in total at time `at`; bytes per second over the window, once it spans half a second.
    pub fn push(&mut self, at: Duration, bytes: u64) -> Option<f64> {
        if self.samples.back().is_some_and(|&(t, b)| b > bytes || t > at) {
            // A new download (or a clock that went back): start over.
            self.samples.clear();
        }
        self.samples.push_back((at, bytes));
        while self.samples.len() > 2 && self.samples.get(1).is_some_and(|&(t, _)| at.saturating_sub(t) >= RATE_WINDOW) {
            self.samples.pop_front();
        }
        let &(t0, b0) = self.samples.front()?;
        let span = at.saturating_sub(t0).as_secs_f64();
        (span >= 0.5).then(|| (bytes - b0) as f64 / span)
    }
}

/// The user's choice from the settings as the choice takes it. A catalog id must be in the catalog; a file must still
/// be a readable `.gguf` (instruct models: the turn format, as the engine's `setup --choice`).
pub fn user_choice(source: &ModelSource) -> Result<UserChoice, String> {
    match source {
        ModelSource::Catalog { id } => crate::catalog::model(id).map(UserChoice::Catalog).ok_or_else(|| format!("the model {id} is not in the catalog")),
        ModelSource::UserFile { path } => {
            ModelSource::user_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let size_bytes = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.len();
            Ok(UserChoice::File { path: path.clone(), size_bytes, prompt_format: PromptFormat::Turn })
        }
    }
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Ready,
    Failed,
    Cancelled,
    /// Stopped before the first model download: it waits for [`Control::allow_download`].
    Waiting,
}

/// The first run with its state, across runs (a resumed run keeps what the previous one found).
pub struct FirstRun {
    pub state: State,
    layout: Layout,
    clock: Box<dyn Fn() -> Duration + Send>,
    rate: Rate,
    checks: Vec<DeviceCheck>,
    device: Option<Device>,
    /// The first model download may start; `false` stops before it at the stage `not_downloaded` ([`drive`] sets it
    /// from [`Control`]).
    pub allow_download: bool,
    /// The user's own model may download only when it is [`FirstRun::approved`] (its button); `approved_any` lets
    /// every model download (a run without [`Control`], as the tests drive it).
    pub approved_any: bool,
    pub approved: Option<String>,
}

impl FirstRun {
    /// `clock` is monotonic time (the download speed is measured against it).
    pub fn new(layout: Layout, clock: Box<dyn Fn() -> Duration + Send>) -> FirstRun {
        let mut state = State::new();
        state.models = MODELS.iter().map(row).collect();
        sort_rows(&mut state.models);
        FirstRun { state, layout, clock, rate: Rate::default(), checks: Vec::new(), device: None, allow_download: true, approved_any: true, approved: None }
    }

    /// Runs the order once with the user's choice `source`. On [`End::Cancelled`] the stage is left as it was: the
    /// caller tells a cancel from a restart with a new choice ([`drive`]).
    pub fn run(&mut self, a: &mut dyn Actions, source: Option<&ModelSource>, cancel: &AtomicBool, publish: &mut dyn FnMut(&State)) -> End {
        let s = &mut self.state;
        s.progress = None;
        s.retrying = None;
        s.problem = None;
        s.user_choice_problem = None;
        s.download_next = None;
        s.disk = None;
        s.pending = None;
        let choice = match source.map(user_choice) {
            Some(Ok(c)) => Some(c),
            Some(Err(e)) => {
                self.state.user_choice_problem = Some(e);
                None
            }
            None => None,
        };
        // The rows show the new choice at once, with what the previous run found; detection and the probes of the
        // bundles take seconds (in a UI test run a radio button followed a click only after 8 s).
        self.refresh_rows(a, source, choice.as_ref());
        self.set_stage(Stage::Hardware, publish);
        let hw = match a.hardware() {
            Ok(hw) => hw,
            Err(e) => return self.fail(format!("cannot detect this computer: {e}"), publish),
        };
        self.state.hardware = Some(hw.clone());
        self.refresh_rows(a, source, choice.as_ref());
        self.set_stage(Stage::Libraries, publish);

        let libs: Vec<Item> = needed_bundles(&hw).into_iter().map(|k| Item::bundle(&self.layout, library_bundle(k))).filter(|i| !a.is_ready(i)).collect();
        if !libs.is_empty()
            && let Some(end) = self.download(a, &libs, Stage::Libraries, cancel, publish)
        {
            return end;
        }
        let bundles = match a.probe_bundles() {
            Ok(b) => b,
            Err(e) => return self.fail(e, publish),
        };
        if cancel.load(Ordering::Relaxed) {
            return End::Cancelled;
        }

        let mut downloaded: Vec<String> = Vec::new();
        for _ in 0..MAX_ROUNDS {
            let models: Vec<(&'static CatalogModel, PathBuf)> =
                MODELS.iter().filter(|m| a.is_ready(&Item::model(&self.layout, m))).map(|m| (m, self.layout.models.join(m.hf_file))).collect();
            let own_file = matches!(choice, Some(UserChoice::File { .. }));
            self.set_stage(if models.is_empty() && !own_file { Stage::Choice } else { Stage::SpeedProbe }, publish);
            let decision = match a.choose(&hw, &bundles, &models, choice.as_ref()) {
                Ok(d) => d,
                Err(e) => return self.fail(e, publish),
            };
            if cancel.load(Ordering::Relaxed) {
                return End::Cancelled;
            }
            self.apply(&decision);
            self.refresh_rows(a, source, choice.as_ref());
            if let Some(wanted) = decision.download_first.clone() {
                // The user's own model, not the first-model rule the choice fell back to.
                let by_user = matches!(&choice, Some(UserChoice::Catalog(m)) if m.id == wanted);
                // A model chosen in the list is only marked: it downloads on its own button.
                // Meanwhile the program's own choice among the models on disk runs.
                if by_user && !self.approved_any && self.approved.as_deref() != Some(wanted.as_str()) {
                    self.state.pending = Some(wanted.clone());
                    let own = match a.choose(&hw, &bundles, &models, None) {
                        Ok(d) => d,
                        Err(e) => return self.fail(e, publish),
                    };
                    if own.model.is_some() {
                        self.apply(&own);
                        self.refresh_rows(a, source, choice.as_ref());
                        self.set_stage(Stage::Ready, publish);
                        return End::Ready;
                    }
                    self.set_stage(Stage::NotDownloaded, publish);
                    return End::Waiting;
                }
                let Some(id) = self.fit_disk(a, &wanted, &decision, by_user) else {
                    let problem = match &self.state.disk {
                        Some(d) => format!("not enough free disk space for {}: {} MiB needed, {} MiB free", d.model, d.need_bytes >> 20, d.free_bytes >> 20),
                        None => format!("not enough free disk space for {wanted}"),
                    };
                    return self.fail(problem, publish);
                };
                // The program's own first download waits for «Download the model»; the user's own model passed its
                // own gate above (its button, kept in the settings across a restart).
                if !by_user && !self.allow_download {
                    self.state.pending = Some(id);
                    self.set_stage(Stage::NotDownloaded, publish);
                    return End::Waiting;
                }
                self.state.pending = None;
                if downloaded.contains(&id) {
                    return self.fail(format!("{id} was downloaded but the choice does not see it on disk"), publish);
                }
                let Some(item) = crate::catalog::model(&id).map(|m| Item::model(&self.layout, m)) else {
                    return self.fail(format!("the model {id} is not in the catalog"), publish);
                };
                downloaded.push(id);
                if let Some(end) = self.download(a, &[item], Stage::Download, cancel, publish) {
                    return end;
                }
                continue;
            }
            if decision.model.is_none() {
                let problem = decision.problem.clone().unwrap_or_else(|| "no model could be chosen".into());
                return self.fail(problem, publish);
            }
            if let Some(next) = decision.download_next.clone().filter(|id| !decision.keeps_up && !downloaded.contains(id))
                && let Some(id) = self.fit_disk(a, &next, &decision, false)
                && let Some(item) = crate::catalog::model(&id).map(|m| Item::model(&self.layout, m))
            {
                downloaded.push(id);
                if let Some(end) = self.download(a, &[item], Stage::Download, cancel, publish) {
                    return end;
                }
                continue;
            }
            self.note_recommended_disk(a, choice.is_some());
            self.set_stage(Stage::Ready, publish);
            return End::Ready;
        }
        self.fail("the choice did not settle".into(), publish)
    }

    /// The bytes of a model already on disk from an earlier, unfinished download (the file is written in place).
    fn partial(&self, m: &CatalogModel) -> u64 {
        std::fs::metadata(Item::model(&self.layout, m).download_path()).map_or(0, |md| md.len())
    }

    /// The model to download for `wanted` with the free disk space: `wanted` when it fits; for the
    /// program's own choice the next lighter model of the first-model ladder that a usable device holds and the disk
    /// fits; `None` when nothing fits, or when the user's own choice does not fit (the program does not replace it).
    /// [`State::disk`] says which model did not fit and what was taken.
    fn fit_disk(&mut self, a: &mut dyn Actions, wanted: &str, decision: &Decision, by_user: bool) -> Option<String> {
        let Some(m) = crate::catalog::model(wanted) else { return Some(wanted.to_string()) };
        let Some(free) = a.disk_free(&self.layout.models) else { return Some(wanted.to_string()) };
        let partial = self.partial(m);
        if fits_disk(free, m.size_bytes, partial) {
            return Some(wanted.to_string());
        }
        let taken = if by_user {
            None
        } else {
            let below = FIRST_MODEL_LADDER.iter().position(|id| *id == wanted).map_or(FIRST_MODEL_LADDER.len(), |i| i + 1);
            let held = |id: &&str| decision.checks.iter().any(|c| c.skipped.is_none() && c.candidates.iter().any(|x| x == id));
            let lighter: Vec<&str> = FIRST_MODEL_LADDER[below..].iter().copied().filter(held).collect();
            let size_partial = |id: &str| crate::catalog::model(id).map_or((u64::MAX / 2, 0), |c| (c.size_bytes, self.partial(c)));
            lighter_that_fits(&lighter, free, &size_partial)
        };
        self.state.disk = Some(DiskShort { model: wanted.to_string(), need_bytes: disk_need(m.size_bytes, partial), free_bytes: free, taken: taken.clone() });
        taken
    }

    /// At the end of a run of the program's own choice: when the recommended model is not on disk and the disk would
    /// not fit it, [`State::disk`] says so with the model in use, so the note stays after the download that it caused.
    fn note_recommended_disk(&mut self, a: &mut dyn Actions, user_chose: bool) {
        if user_chose || self.state.disk.is_some() {
            return;
        }
        let Some(rec) = self.state.recommended.clone() else { return };
        let Some(m) = crate::catalog::model(&rec) else { return };
        if self.state.model.as_deref() == Some(rec.as_str()) || a.is_ready(&Item::model(&self.layout, m)) {
            return;
        }
        let Some(free) = a.disk_free(&self.layout.models) else { return };
        let partial = self.partial(m);
        if !fits_disk(free, m.size_bytes, partial) {
            self.state.disk = Some(DiskShort { model: rec, need_bytes: disk_need(m.size_bytes, partial), free_bytes: free, taken: self.state.model.clone() });
        }
    }

    /// Shows the stage `cancelled` (a cancel by the user, not a restart).
    pub fn mark_cancelled(&mut self, publish: &mut dyn FnMut(&State)) {
        self.state.progress = None;
        self.state.retrying = None;
        for r in &mut self.state.models {
            r.downloading = false;
        }
        self.set_stage(Stage::Cancelled, publish);
    }

    fn set_stage(&mut self, stage: Stage, publish: &mut dyn FnMut(&State)) {
        self.state.stage = stage;
        publish(&self.state);
    }

    fn fail(&mut self, problem: String, publish: &mut dyn FnMut(&State)) -> End {
        self.state.problem = Some(problem);
        self.state.progress = None;
        for r in &mut self.state.models {
            r.downloading = false;
        }
        self.set_stage(Stage::Error, publish);
        End::Failed
    }

    /// Downloads `items` showing `stage`; `Some(end)` when the run must stop.
    fn download(&mut self, a: &mut dyn Actions, items: &[Item], stage: Stage, cancel: &AtomicBool, publish: &mut dyn FnMut(&State)) -> Option<End> {
        self.rate.reset();
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        for r in &mut self.state.models {
            r.downloading = names.contains(&r.id.as_str());
        }
        let first = &items[0];
        let all_total = items.iter().map(|i| i.size).sum();
        self.state.progress =
            Some(Progress { item: first.name.clone(), item_received: 0, item_total: first.size, all_received: 0, all_total, bytes_per_s: None, eta_s: None, unpacking: false });
        self.state.retrying = None;
        self.set_stage(stage, publish);
        let (state, rate, clock) = (&mut self.state, &mut self.rate, &self.clock);
        let mut on_event = |e: FetchEvent| {
            match e {
                FetchEvent::Progress { item, received, total, all_received, all_total } => {
                    let speed = rate.push(clock(), all_received);
                    let eta = speed.filter(|v| *v > 0.0).map(|v| all_total.saturating_sub(all_received) as f64 / v);
                    state.progress = Some(Progress {
                        item,
                        item_received: received,
                        item_total: total,
                        all_received,
                        all_total,
                        bytes_per_s: speed,
                        eta_s: eta,
                        unpacking: false,
                    });
                    state.retrying = None;
                }
                FetchEvent::Retrying { item, attempt, pause_ms, reason } => {
                    rate.reset();
                    state.retrying = Some(Retrying { item, attempt, pause_ms, reason });
                }
                FetchEvent::Unpacking { item } => {
                    if let Some(p) = state.progress.as_mut().filter(|p| p.item == item) {
                        p.unpacking = true;
                    }
                }
                FetchEvent::Ready { item } => {
                    if let Some(r) = state.models.iter_mut().find(|r| r.id == item) {
                        r.on_disk = true;
                        r.downloading = false;
                    }
                }
            }
            publish(state);
        };
        let result = a.fetch(items, cancel, &mut on_event);
        self.state.progress = None;
        self.state.retrying = None;
        for r in &mut self.state.models {
            r.downloading = false;
        }
        match result {
            Ok(()) => None,
            Err(FetchError::Cancelled) => Some(End::Cancelled),
            Err(e) => Some(self.fail(format!("download failed: {e}"), publish)),
        }
    }

    fn apply(&mut self, d: &Decision) {
        self.checks = d.checks.clone();
        self.device = d.device;
        let s = &mut self.state;
        s.model = d.model.clone();
        s.model_name = d.model.as_deref().map(|id| match crate::catalog::model(id) {
            Some(m) => m.name.to_string(),
            None => own_file_name(id),
        });
        s.accelerator = d.accelerator;
        s.keeps_up = d.model.as_ref().map(|_| d.keeps_up);
        s.download_next = d.download_next.clone();
        s.recommended = d.recommended.clone();
        if d.user_choice_problem.is_some() {
            s.user_choice_problem = d.user_choice_problem.clone();
        }
        s.target_p95_ms = d.target_p95_ms;
    }

    fn refresh_rows(&mut self, a: &mut dyn Actions, source: Option<&ModelSource>, choice: Option<&UserChoice>) {
        let cache = a.speed_cache();
        let now = a.unix_now();
        let usable: Vec<&DeviceCheck> = self.checks.iter().filter(|c| c.llama_device.is_some()).collect();
        let speed_check = usable.iter().copied().find(|c| Some(c.device) == self.device).or_else(|| usable.first().copied());
        let target = self.state.target_p95_ms;
        let hw = self.state.hardware.clone();
        let p95_of = |id: &str| -> Option<f64> {
            let (hw, check) = (hw.as_ref()?, speed_check?);
            cache.get(&speed_key(hw, id, check), now)?.first_word_p95_ms
        };
        let fits_any = |need: &dyn Fn(Accelerator) -> u64| -> Option<bool> {
            (!self.checks.is_empty()).then(|| usable.iter().any(|c| need(c.device.accelerator) <= c.budget_bytes))
        };
        let mut rows = Vec::with_capacity(MODELS.len());
        for m in MODELS {
            let mut r = row(m);
            r.on_disk = a.is_ready(&Item::model(&self.layout, m));
            r.downloading = self.state.models.iter().any(|o| o.id == r.id && o.downloading);
            r.selected = matches!(source, Some(ModelSource::Catalog { id }) if id == m.id);
            r.in_use = self.state.model.as_deref() == Some(m.id);
            r.fits = fits_any(&|acc| select::memory_need(m, acc).bytes);
            r.p95_ms = p95_of(m.id);
            r.keeps_up = r.p95_ms.map(|t| t <= target);
            rows.push(r);
        }
        sort_rows(&mut rows);
        self.state.models = rows;
        self.state.disk_free_bytes = a.disk_free(&self.layout.models);
        self.state.own_file = match (source, choice) {
            (Some(ModelSource::UserFile { path }), Some(UserChoice::File { size_bytes, .. })) => Some(own_row(path, *size_bytes)),
            (Some(ModelSource::UserFile { path }), _) => Some(own_row(path, 0)),
            _ => None,
        };
        if let Some(own) = self.state.own_file.as_mut() {
            own.in_use = self.state.model.as_deref() == Some(own.id.as_str());
            let size = own.size_bytes;
            own.fits = if size == 0 { Some(false) } else { fits_any(&|_| user_file_need_bytes(size)) };
            own.p95_ms = p95_of(&own.id);
            own.keeps_up = own.p95_ms.map(|t| t <= target);
        }
    }
}

fn row(m: &CatalogModel) -> ModelRow {
    ModelRow {
        id: m.id.to_string(),
        name: m.name.to_string(),
        group: m.group,
        size_bytes: m.size_bytes,
        on_disk: false,
        downloading: false,
        selected: false,
        in_use: false,
        fits: None,
        p95_ms: None,
        keeps_up: None,
        in_table: FIRST_MODEL_LADDER.contains(&m.id),
    }
}

fn own_row(path: &Path, size_bytes: u64) -> OwnFileRow {
    OwnFileRow {
        id: user_file_id(path, size_bytes),
        path: path.display().to_string(),
        name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        size_bytes,
        in_use: false,
        fits: None,
        p95_ms: None,
        keeps_up: None,
    }
}

/// The file name inside an own-file id (`file:<name>:<size>`).
fn own_file_name(id: &str) -> String {
    let rest = id.strip_prefix("file:").unwrap_or(id);
    rest.rsplit_once(':').map_or(rest, |(name, _)| name).to_string()
}

/// Light, medium, senior; inside a group from the smallest file.
fn sort_rows(rows: &mut [ModelRow]) {
    let rank = |g: ModelGroup| match g {
        ModelGroup::Light => 0,
        ModelGroup::Medium => 1,
        ModelGroup::Senior => 2,
    };
    rows.sort_by_key(|r| (rank(r.group), r.size_bytes));
}

/// Commands from the windows to the first run, shared with the thread that runs [`drive`].
pub struct Control {
    cancel: AtomicBool,
    ctl: Mutex<Ctl>,
    wake: Condvar,
}

struct Ctl {
    source: Option<ModelSource>,
    /// The user asked for a model download (the button, an own choice, or earlier, as the settings keep it).
    download: bool,
    /// The model of the user's choice whose button was pressed: it may download.
    approved: Option<String>,
    /// A run is wanted.
    run: bool,
    running: bool,
    /// The current run is cancelled because the choice changed: it starts again, the stage `cancelled` is not shown.
    restart: bool,
    quit: bool,
}

impl Control {
    /// A control that starts a run at once with the choice from the settings. `download`: the user asked for a model
    /// download before (the settings keep it); a choice of his own counts as asking too.
    /// `approved`: the model of the user's choice whose download was asked for (the settings keep it).
    pub fn new(source: Option<ModelSource>, download: bool, approved: Option<String>) -> Control {
        Control {
            cancel: AtomicBool::new(false),
            ctl: Mutex::new(Ctl { source, download, approved, run: true, running: false, restart: false, quit: false }),
            wake: Condvar::new(),
        }
    }

    /// The button «Download (size)» of the model the user chose: it downloads now.
    pub fn approve(&self, id: &str) {
        let mut c = self.lock();
        c.approved = Some(id.to_string());
        c.download = true;
        c.run = true;
        if c.running {
            c.restart = true;
            self.cancel.store(true, Ordering::Relaxed);
        }
        self.wake.notify_all();
    }

    /// The button «Download the model»: the first download may start; a run starts.
    pub fn allow_download(&self) {
        let mut c = self.lock();
        c.download = true;
        c.run = true;
        self.wake.notify_all();
    }

    fn lock(&self) -> MutexGuard<'_, Ctl> {
        self.ctl.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The user chose a model (`None`: the program chooses): a running download is cancelled and the order starts
    /// again with this choice.
    pub fn choose(&self, source: Option<ModelSource>) {
        let mut c = self.lock();
        c.source = source;
        c.run = true;
        if c.running {
            c.restart = true;
            self.cancel.store(true, Ordering::Relaxed);
        }
        self.wake.notify_all();
    }

    /// Stops the running download (stage `cancelled`); [`Control::resume`] starts again.
    pub fn cancel(&self) {
        let c = self.lock();
        if c.running {
            self.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Starts the order again after a cancel or an error. Asked while a run is still finishing (the window saw its
    /// error a moment before the run returned), the order runs once more after it.
    pub fn resume(&self) {
        let mut c = self.lock();
        c.run = true;
        self.wake.notify_all();
    }

    /// Ends [`drive`]: the running step is cancelled.
    pub fn quit(&self) {
        let mut c = self.lock();
        c.quit = true;
        self.cancel.store(true, Ordering::Relaxed);
        self.wake.notify_all();
    }

    pub fn source(&self) -> Option<ModelSource> {
        self.lock().source.clone()
    }
}

/// Runs the first run whenever [`Control`] asks for it, until [`Control::quit`]. Blocks: give it a thread.
pub fn drive(flow: &mut FirstRun, a: &mut dyn Actions, control: &Control, publish: &mut dyn FnMut(&State)) {
    loop {
        let source = {
            let mut c = control.lock();
            while !c.run && !c.quit {
                c = control.wake.wait(c).unwrap_or_else(|e| e.into_inner());
            }
            if c.quit {
                return;
            }
            c.run = false;
            c.restart = false;
            c.running = true;
            control.cancel.store(false, Ordering::Relaxed);
            flow.allow_download = c.download;
            flow.approved_any = false;
            flow.approved = c.approved.clone();
            c.source.clone()
        };
        let end = flow.run(a, source.as_ref(), &control.cancel, publish);
        let mut c = control.lock();
        c.running = false;
        if c.quit {
            return;
        }
        if end == End::Cancelled && !c.restart {
            drop(c);
            flow.mark_cancelled(publish);
        }
    }
}
