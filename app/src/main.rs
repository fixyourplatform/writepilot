//! WritePilot: the background application with its tray icon, without a web host: the
//! windows the user opens (wizard, settings, Rewrite) are drawn by the window process `ui\WritePilot.UI.exe`, which
//! reaches this process through a named pipe (`ipc`, `commands`).
//!
//! - one instance (`host::single_instance`): a second start opens the window of the first one and ends;
//! - the main thread runs the message loop of the hidden host window and the tray (`host`);
//! - the first run (`writepilot_core::firstrun`) runs on its own thread; its state goes to the window (event `state`,
//!   at most 10 times a second), to the tray icon (at most twice a second) and, one line per change of stage, to
//!   `<local data>/logs/app.log`;
//! - every change of the settings is saved at once and handed to the main-process loop (`runtime_link`), whose events
//!   feed the diagnostics section; saved texts and Statistics are read and deleted through it;
//! - the cloud model of Rewrite is chosen by one command that checks the model, the key file and the
//!   address first; the key stays in the user's file, the window gets only its last characters.

#![windows_subsystem = "windows"]

mod actions;
mod app_icons;
mod system_integration;
mod env;
mod journal;
mod native_crash;
mod log_view;
mod rewrite_window;
mod skills_config;
mod hint_trace;
mod commands;
mod host;
mod ipc;
mod runtime_link;
mod tray;
mod telemetry;
mod telemetry_crash;
mod ui_process;
mod updater;
#[cfg(test)]
mod contract_tests;

/// Test only: the samples of the window contract are parsed into the answer types, whose fixed texts are
/// `&'static str` (contract_tests); a parsed text is leaked for the test's lifetime.
/// A fixed text of an answer to the window process. An alias: serde would borrow a written-out `&'static str` from the
/// input, and the test-only `Deserialize` (crate::leak) could not parse from a `serde_json::Value`.
pub(crate) type Fixed = &'static str;

#[cfg(test)]
mod leak {
    use serde::{Deserialize, Deserializer};

    pub fn str<'de, D: Deserializer<'de>>(d: D) -> Result<&'static str, D::Error> {
        Ok(&*String::deserialize(d)?.leak())
    }

    pub fn opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<&'static str>, D::Error> {
        Ok(Option::<String>::deserialize(d)?.map(|s| &*s.leak()))
    }

    pub fn pairs<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Vec<(T, &'static str)>, D::Error> {
        Ok(Vec::<(T, String)>::deserialize(d)?.into_iter().map(|(t, s)| (t, &*s.leak())).collect())
    }
}

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use host::App;
use serde_json::json;
use writepilot_core::apps::{self, AppClass};
use writepilot_core::catalog::{self, ModelSource};
use writepilot_core::cloud::{self, CloudSettings, Provider};
use writepilot_core::fetch::Layout;
use writepilot_core::firstrun::{self, Control, FirstRun, State as FlowState, Stage};
use writepilot_core::personal::instructions::default_for_locale;
use writepilot_core::recommend;
use writepilot_core::rules::{AppRule, RuleKey};
use writepilot_core::settings::{EditablePatch, Language, SETTINGS_FILE, Settings, SettingsFile, StripAt};
use writepilot_core::stats::{Count, Day};
use writepilot_runtime::{Deletion, RuntimeEvent};

const EMIT_EVERY: Duration = Duration::from_millis(100);
const TRAY_EVERY: Duration = Duration::from_millis(500);

/// Everything the commands, the first-run thread and the pump share.
struct Shared {
    state: Mutex<FlowState>,
    /// Increases with every published state.
    version: AtomicU64,
    control: Arc<Control>,
    settings: Mutex<Settings>,
    /// Every save goes through it; after a start that could not read the file it refuses.
    settings_file: SettingsFile,
    /// The language at start (the tray menu is built in it); the window follows the settings ([`Shared::lang_now`]).
    lang: Language,
    /// The main-process loop and its diagnostics.
    link: Arc<runtime_link::Link>,
    /// The Rewrite window (`Ctrl+D`).
    rewrite: rewrite_window::Rewrite,
    /// Screen recognition runs now: the tray icon shows it.
    recognizing: AtomicBool,
    /// A click on the field icon asked for the settings of this app or site, until the window takes it.
    open_app: Mutex<Option<String>>,
    /// Update of the portable version.
    updater: Arc<updater::Updater>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    /// Saves the user's model in the settings and hands it to the first run.
    fn choose(&self, source: ModelSource) -> Result<(), String> {
        self.save_settings(|s| s.model = Some(source.clone()))?;
        self.control.choose(Some(source));
        Ok(())
    }
}

type Shell = Arc<Shared>;

fn get_state(shared: &Shell) -> FlowState {
    lock(&shared.state).clone()
}

/// `ru` or `en`: the language of the settings, `system` resolved by the language of Windows.
fn get_language(shared: &Shell) -> &'static str {
    shared.lang_now().code()
}

fn choose_model(id: String, shared: &Shell) -> Result<(), String> {
    if catalog::model(&id).is_none() {
        return Err(format!("the model {id} is not in the catalog"));
    }
    shared.choose(ModelSource::Catalog { id })
}

/// "Take the recommended model": the recommended model becomes the choice, downloaded when it is not on disk, as
/// «Download / Use the recommended model» says. Dropping the choice instead would let the program
/// take a lighter model already on disk, not the recommended one.
fn choose_recommended(shared: &Shell) -> Result<(), String> {
    let id = lock(&shared.state).recommended.clone().ok_or("no model is recommended yet")?;
    shared.choose(ModelSource::Catalog { id: id.clone() })?;
    // The button says «Download / Use the recommended model»: it asks for the download too.
    approve(&shared, &id)
}

/// The button «Download (size)» of the model chosen in the list: a choice only marks a model, it downloads on this
/// button.
fn download_chosen(shared: &Shell) -> Result<(), String> {
    let id = match &lock(&shared.settings).model {
        Some(ModelSource::Catalog { id }) => id.clone(),
        _ => return Err("no catalog model is chosen".into()),
    };
    approve(&shared, &id)
}

fn approve(shared: &Shared, id: &str) -> Result<(), String> {
    shared.save_settings(|s| {
        s.download_asked = true;
        s.download_model = Some(id.to_string());
    })?;
    shared.control.approve(id);
    Ok(())
}

/// The button «Download the model»: the first download starts and the settings keep that it was asked for.
fn start_download(shared: &Shell) -> Result<(), String> {
    shared.save_settings(|s| s.download_asked = true)?;
    shared.control.allow_download();
    Ok(())
}

/// «Not now» to the offer of a new recommendation: remembered for this recommendation.
fn dismiss_recommended(shared: &Shell) -> Result<(), String> {
    let rec = lock(&shared.state).recommended.clone();
    shared.save_settings(|s| s.recommended_dismissed = rec)?;
    lock(&shared.state).switch_offer = None;
    shared.version.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

/// An own `.gguf` model; the window process chose the file in its dialog.
fn choose_file(path: String, shared: &Shell) -> Result<Option<String>, String> {
    let path = PathBuf::from(path);
    let source = ModelSource::user_file(&path).map_err(|e| e.to_string())?;
    shared.choose(source)?;
    Ok(Some(path.display().to_string()))
}

/// The app or site whose settings a click on the field icon asked for, once (`None` when none waits).
fn take_open_app(shared: &Shell) -> Option<String> {
    lock(&shared.open_app).take()
}

/// A click on the field icon: the window opens at the settings of the field's app or site.
fn open_app_settings(app: &App, exe: &str, domain: Option<&str>) {
    let name = domain.map_or_else(|| exe.to_string(), str::to_string);
    if let Some(shared) = app.shared() {
        *lock(&shared.open_app) = Some(name.clone());
    }
    open_window(app);
    app.emit("open_app", name);
}

fn cancel_download(shared: &Shell) {
    shared.control.cancel();
}

fn resume_download(shared: &Shell) {
    shared.control.resume();
}

/// What the wizard needs from the settings and from Windows besides the first-run state.
#[derive(serde::Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
struct Wizard {
    screen_context: bool,
    clipboard_context: bool,
    engine_ready: bool,
    engine_problem: Option<String>,
    /// The own text suggestions of Windows for the physical keyboard; `None` when they cannot be read.
    windows_suggestions: Option<bool>,
}

fn get_wizard(shared: &Shell) -> Wizard {
    let (screen_context, clipboard_context, lang) = {
        let settings = lock(&shared.settings);
        (settings.screen_context, settings.clipboard_context, settings.language.resolve(env::system_language()))
    };
    let diagnostics = shared.link.diagnostics(lang);
    let engine_ready = diagnostics.engine.as_ref().is_some_and(|engine| engine.state == "ready");
    let engine_problem = diagnostics.loop_problem.or_else(|| diagnostics.engine.and_then(|engine| engine.reason));
    Wizard { screen_context, clipboard_context, engine_ready, engine_problem, windows_suggestions: env::windows_suggestions_on().ok() }

}

impl Shared {
    /// Changes, saves and hands the settings to the loop. A change that cannot be saved is not kept.
    fn save_settings(&self, change: impl FnOnce(&mut Settings)) -> Result<(), String> {
        let mut s = lock(&self.settings);
        let mut next = s.clone();
        change(&mut next);
        self.settings_file.save(&next).map_err(|e| self.save_error(e))?;
        *s = next;
        telemetry::set_mode(s.reports());
        self.link.apply(&s, env::utc_offset_min());
        Ok(())
    }

    /// The user dropped the dragged suggestion strip at `at`: saved without handing the settings to
    /// the loop again, which already shows the strip there (a full hand-over would redo the suggestion state).
    fn save_strip_at(&self, at: (i32, i32)) -> Result<(), String> {
        let mut s = lock(&self.settings);
        let mut next = s.clone();
        next.strip_at = Some(StripAt { x: at.0, y: at.1 });
        self.settings_file.save(&next).map_err(|e| self.save_error(e))?;
        *s = next;
        self.link.set_strip_at(Some(at));
        Ok(())
    }

    /// Why a save wrote nothing, as the window shows it.
    fn save_error(&self, error: std::io::Error) -> String {
        format!("cannot save {}: {error}", self.settings_file.path().display())
    }

    /// The language of the window now: the setting, `system` resolved by the language of Windows.
    fn lang_now(&self) -> Language {
        lock(&self.settings).language.resolve(env::system_language())
    }

    fn settings_view(&self) -> SettingsView {
        let settings = lock(&self.settings).clone();
        let mut keys: Vec<RuleKey> = settings.suggest.rules.iter().map(|(key, _)| key.clone()).collect();
        for builtin in apps::builtin_apps() {
            let key = RuleKey::App(builtin.exe.into());
            if !keys.contains(&key) { keys.push(key); }
        }
        let rules = keys.iter().map(|key| {
            let mut info = RuleInfo::of(key);
            info.custom = settings.suggest.rules.get(key).is_some();
            info
        }).collect();
        let rewrite = RewriteView::of(&settings.cloud, self.lang_now() == Language::Ru);
        SettingsView { settings, rules, rewrite, system_language: env::system_language().code() }
    }

    /// A new per-app or per-site entry from what the user typed or picked. Adding a code editor is what
    /// turns its side AI chats on.
    fn add_rule(&self, input: &str) -> Result<SettingsView, String> {
        let ru = self.lang_now() == Language::Ru;
        let Some(key) = apps::rule_key(input) else {
            return Err(if ru { format!("«{}» не похоже ни на программу .exe, ни на адрес сайта", input.trim()) } else { format!("“{}” is neither a program .exe nor a site address", input.trim()) });
        };
        let name = RuleInfo::of(&key).name;
        if lock(&self.settings).suggest.rules.get(&key).is_some() {
            return Err(if ru { format!("{name} уже в списке") } else { format!("{name} is already in the list") });
        }
        let code_editor = matches!(&key, RuleKey::App(k) if apps::classify(k) == AppClass::CodeEditor);
        let rule = AppRule { editor_enabled: code_editor, ..AppRule::default() };
        self.save_settings(|s| {
            s.suggest.rules.set(key, rule);
        })?;
        Ok(self.settings_view())
    }
}

/// One per-app or per-site entry as the window lists it.
#[derive(serde::Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
struct RuleInfo {
    /// As stored (`{"App": "winword"}`, `{"Site": "mail.google.com"}`).
    key: RuleKey,
    /// `winword.exe` or `mail.google.com`.
    name: String,
    /// A site (domain), not a program.
    site: bool,
    /// VS Code, Cursor, Windsurf: «Complete in Code Editors» applies.
    code_editor: bool,
    /// The key its saved texts are counted under (`writepilot_core::personal::scope`).
    scope: String,
    builtin: bool,
    custom: bool,
    #[cfg_attr(test, serde(deserialize_with = "crate::leak::opt"))]
    restriction: Option<crate::Fixed>,
    locked: bool,
}

impl RuleInfo {
    fn of(key: &RuleKey) -> RuleInfo {
        let builtin = match key { RuleKey::App(k) => apps::builtin(k), RuleKey::Site(_) => None };
        let restriction = builtin.as_ref().map(|entry| match entry.class {
            AppClass::Terminal => "terminal", AppClass::CodeEditor => "code_editor",
            AppClass::PasswordManager => "password_manager", AppClass::RemoteDesktop => "remote_desktop",
            AppClass::Normal => "normal",
        });
        let (name, site, scope, code_editor) = match key {
            RuleKey::App(k) => (format!("{k}.exe"), false, k.clone(), apps::classify(k) == AppClass::CodeEditor),
            RuleKey::Site(h) => (h.clone(), true, h.clone(), false),
        };
        RuleInfo { key: key.clone(), name, site, scope, code_editor, builtin: builtin.is_some(), custom: false,
            locked: builtin.as_ref().is_some_and(|entry| entry.locked), restriction }
    }
}

/// The model of Rewrite as the settings window shows it.
#[derive(serde::Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
struct RewriteView {
    /// Rewrite goes to the cloud model: chosen, and its permission holds for the provider and the address.
    cloud_chosen: bool,
    provider: Provider,
    /// The address requests go to; `custom_address` when it is not the provider's own.
    address: String,
    custom_address: bool,
    model: String,
    key_file: Option<String>,
    /// The last characters of the key in the file (empty for a short key); `None` with `key_problem`.
    key_tail: Option<String>,
    key_problem: Option<String>,
    /// The own address of each provider, for the address field's hint.
    #[cfg_attr(test, serde(deserialize_with = "crate::leak::pairs"))]
    default_addresses: Vec<(Provider, crate::Fixed)>,
}

impl RewriteView {
    fn of(c: &CloudSettings, ru: bool) -> RewriteView {
        let (key_tail, key_problem) = match c.key_file.as_deref().map(cloud::key_tail) {
            Some(Ok(tail)) => (Some(tail), None),
            Some(Err(e)) => (None, Some(if ru { e.message_ru() } else { e.message_en() })),
            None => (None, None),
        };
        RewriteView {
            cloud_chosen: c.cloud_chosen(),
            provider: c.provider(),
            address: c.base_url().to_string(),
            custom_address: c.base_url().trim_end_matches('/') != c.provider().default_base_url(),
            model: c.model.clone(),
            key_file: c.key_file.as_ref().map(|p| p.display().to_string()),
            key_tail,
            key_problem,
            default_addresses: Provider::ALL.iter().map(|p| (*p, p.default_base_url())).collect(),
        }
    }
}

/// The settings as the settings window shows them.
#[derive(serde::Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
struct SettingsView {
    settings: Settings,
    rules: Vec<RuleInfo>,
    rewrite: RewriteView,
    /// What «As in Windows» means for the interface language.
    #[cfg_attr(test, serde(deserialize_with = "crate::leak::str"))]
    system_language: crate::Fixed,
}

fn get_settings(shared: &Shell) -> SettingsView {
    shared.settings_view()
}

/// Sets top-level settings the window changes (`language`, `screen_context`, `clipboard_context`, `suggest`,
/// `auto_update`, `remote_diagnostics`) and saves
/// them at once. The model of Rewrite is not among them: it changes only through [`choose_cloud_rewrite`] and
/// [`choose_local_rewrite`], so its permission cannot be written by a patch.
fn update_settings(patch: serde_json::Map<String, serde_json::Value>, app: &App, shared: &Shell) -> Result<SettingsView, String> {
    let tray_change = patch.get("show_status_item").and_then(serde_json::Value::as_bool);
    let change = EditablePatch::parse(patch)?;
    let previous_tray = lock(&shared.settings).show_status_item.0;
    if let Some(visible) = tray_change { system_integration::set_status_item_visible(app, visible)?; }
    if let Err(reason) = shared.save_settings(|current| change.apply(current)) {
        if tray_change.is_some() { let _ = system_integration::set_status_item_visible(app, previous_tray); }
        return Err(reason);
    }
    Ok(shared.settings_view())
}

fn system_status() -> system_integration::SystemStatus { system_integration::status() }
fn set_launch_at_login(enabled: bool, replace_other: bool) -> Result<bool, String> {
    system_integration::set_launch_at_login(enabled, replace_other)
}
fn open_model_folder(app: &App) -> Result<(), String> {
    system_integration::open_model_folder(&app.local.join("models"))
}
fn open_typing_settings() -> Result<(), String> { system_integration::open_typing_settings() }
fn app_icon(exe: String) -> Result<Option<app_icons::IconPixels>, String> { app_icons::get_icon(&exe) }

/// The families the hint can be drawn in, for the per-app font: bundled and installed.
fn font_families() -> Vec<String> {
    writepilot_runtime::view::font_families()
}

/// «Return the strip to the cursor» (Labs): the strip hangs at the caret again.
fn reset_strip_place(shared: &Shell) -> Result<SettingsView, String> {
    shared.save_settings(|s| s.strip_at = None)?;
    Ok(shared.settings_view())
}

fn add_app_rule(input: String, shared: &Shell) -> Result<SettingsView, String> {
    shared.add_rule(&input)
}

/// A program to add to the per-app settings; the window process chose it in its dialog.
fn pick_app_rule(path: String, shared: &Shell) -> Result<Option<SettingsView>, String> {
    shared.add_rule(&path).map(Some)
}

fn remove_app_rule(key: RuleKey, shared: &Shell) -> Result<SettingsView, String> {
    shared.save_settings(|s| {
        s.suggest.rules.remove(&key);
    })?;
    Ok(shared.settings_view())
}

/// «Reset to Default» of «Custom AI Instructions»: the example for the language and region of Windows.
fn reset_instructions(shared: &Shell) -> Result<SettingsView, String> {
    let text = default_for_locale(&env::locale_tag());
    shared.save_settings(|s| s.suggest.instructions = text)?;
    Ok(shared.settings_view())
}

/// The cloud model the user fills in for Rewrite.
#[derive(serde::Deserialize)]
pub struct CloudChoice {
    provider: Provider,
    /// Empty = the provider's own address.
    address: String,
    model: String,
    key_file: String,
}

/// «Use this model»: the cloud model of Rewrite with its key file and address. Choosing it is the
/// permission to send Rewrite text to this provider at this address; it is checked first (a model, a readable key, an
/// address that passes the checks of a request), so a choice that could not work is not saved.
fn choose_cloud_rewrite(choice: CloudChoice, shared: &Shell) -> Result<SettingsView, String> {
    let ru = shared.lang_now() == Language::Ru;
    let err = |e: cloud::CloudError| if ru { e.message_ru() } else { e.message_en() };
    if choice.model.trim().is_empty() {
        return Err(err(cloud::CloudError::NoModel));
    }
    let key_file = PathBuf::from(choice.key_file.trim());
    if choice.key_file.trim().is_empty() {
        return Err(err(cloud::CloudError::NoKey));
    }
    cloud::key_tail(&key_file).map_err(err)?;
    let address = choice.address.trim();
    cloud::check_base_url(if address.is_empty() { choice.provider.default_base_url() } else { address }).map_err(err)?;
    shared.save_settings(|s| s.cloud.choose_cloud(choice.provider, address, &choice.model, key_file))?;
    Ok(shared.settings_view())
}

/// The local model for Rewrite (the default): the permission of the cloud model is withdrawn.
fn choose_local_rewrite(shared: &Shell) -> Result<SettingsView, String> {
    shared.save_settings(|s| s.cloud.choose_local())?;
    Ok(shared.settings_view())
}

/// Saved texts for «Existing data» and App Settings.
#[derive(serde::Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
struct SavedData {
    total: u64,
    /// App or site key and the number of its texts, the largest first.
    by_scope: Vec<(String, u64)>,
    /// The store and why it cannot be used; `None` when it was never made.
    store: Option<runtime_link::StoreView>,
}

fn saved_data(shared: &Shared) -> Result<SavedData, String> {
    let store = shared.link.store();
    let by_scope = shared.link.saved_counts()?;
    Ok(SavedData { total: by_scope.iter().map(|(_, n)| n).sum(), by_scope, store })
}

fn get_saved_data(shared: &Shell) -> Result<SavedData, String> {
    saved_data(&shared)
}

/// «Delete All…» (`scope` none) or the texts of one app or site; the profile built from them goes with them.
fn delete_saved(scope: Option<String>, shared: &Shell) -> Result<SavedData, String> {
    shared.link.delete_saved(scope.map_or(Deletion::All, Deletion::Scope))?;
    saved_data(&shared)
}

/// Completed and rewritten words.
#[derive(serde::Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
struct Words {
    completed: u64,
    rewritten: u64,
}

impl From<Count> for Words {
    fn from(c: Count) -> Words {
        Words { completed: c.completed, rewritten: c.rewritten }
    }
}

/// Statistics of the last `days` days, today included.
#[derive(serde::Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
struct StatsView {
    /// Active days, the newest first: `YYYY-MM-DD` and the words.
    by_day: Vec<(String, Words)>,
    /// Apps and sites, the most completed words first.
    by_place: Vec<(String, Words)>,
    total: Words,
}

fn get_statistics(days: u32, shared: &Shell) -> Result<StatsView, String> {
    let now_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    let to = Day::local(now_ms, env::utc_offset_min());
    let from = Day::from_days(to.days() - i64::from(days.clamp(1, 3660)) + 1);
    let s = shared.link.statistics(from, to)?;
    let mut by_day: Vec<(String, Words)> = s.by_day.into_iter().map(|(d, c)| (format!("{:04}-{:02}-{:02}", d.year, d.month, d.day), c.into())).collect();
    by_day.reverse();
    let mut by_place = s.by_place;
    by_place.sort_by(|a, b| (b.1.completed + b.1.rewritten).cmp(&(a.1.completed + a.1.rewritten)).then_with(|| a.0.cmp(&b.0)));
    Ok(StatsView { by_day, by_place: by_place.into_iter().map(|(k, c)| (k, c.into())).collect(), total: s.total.into() })
}

/// The state of the main-process loop for the diagnostics section; the first run comes with `get_state`.
fn get_diagnostics(shared: &Shell) -> runtime_link::Diagnostics {
    shared.link.diagnostics(shared.lang_now())
}

/// The version, the mode and the state of the update for General.
fn get_update(shared: &Shell) -> updater::UpdateView {
    shared.updater.view()
}

/// «Check now»: the check thread serves it at once, whatever the setting.
fn check_update_now(shared: &Shell) {
    shared.updater.ask();
}

/// The same explicit restart as the tray command, offered when the download has been verified.
fn apply_update_now(app: &App, shared: &Shell) {
    updater::apply(app, &shared.updater, "settings");
}

/// The application's own technical log; the frontend cannot choose an arbitrary path.
fn get_log_path(app: &App) -> Result<String, String> {
    Ok(app.local.join("logs").join("app.log").to_string_lossy().into_owned())
}

fn read_app_log(app: &App) -> Result<serde_json::Value, String> {
    let path = app.local.join("logs").join("app.log");
    let tail = log_view::read(&path).map_err(|e| format!("The application log could not be read: {e}"))?;
    Ok(json!({"text":tail.text,"truncated":tail.truncated}))
}

fn open_log_folder(app: &App) -> Result<(), String> {
    let path = app.local.join("logs");
    if !path.exists() { return Err("The application log is not available yet".into()); }
    // a fixed path beneath this application's local data directory, no shell command or user-supplied path
    system_integration::shell_open(&windows::core::HSTRING::from(path.as_os_str()))
        .map_err(|e| format!("Windows could not open the application log ({e})"))
}

/// The public installer download in the browser; the installed version does not replace its own files.
fn open_download_page() -> Result<(), String> {
    updater::open_installer()
}

/// The wizard step "Screen context": "Turn on" or "Skip".
fn set_screen_context(on: bool, shared: &Shell) -> Result<(), String> {
    shared.save_settings(|s| {
        if s.improve_positioning.is_none() { s.improve_positioning = Some(s.screen_context); }
        s.screen_context = on;
    })
}

fn set_clipboard_context(on: bool, shared: &Shell) -> Result<(), String> {
    shared.save_settings(|settings| settings.clipboard_context = on)
}

/// Turns the own text suggestions of Windows off and tells what Windows reports afterwards.
fn turn_off_windows_suggestions(app: &App) -> Result<bool, String> {
    env::turn_off_windows_suggestions()?;
    let on = env::windows_suggestions_on()?;
    log_line(app, json!({"event": "windows_suggestions", "on_after_turning_off": on}));
    if on { return Err("Windows still reports text suggestions as on. Check the typing setting in Windows Settings.".into()); }
    Ok(on)
}

/// The button "Done" of the last step: the wizard is not opened by itself any more. The window process closes the
/// window or goes back to the settings itself.
fn finish_wizard(shared: &Shell) -> Result<(), String> {
    shared.save_settings(|s| s.wizard_done = true)
}

/// Opens the main window of the window process (started when it is not running), at the step of the UI probe.
pub(crate) fn open_window(app: &App) {
    app.show("main", probe_step().as_deref());
}

/// Probe of the wizard steps: `WRITEPILOT_UI_STEP=intro|model|model-end|download|
/// screen|try|done` in the environment of `writepilot.exe` opens the wizard at that step (`model-end`: the model
/// list scrolled to its end), and `settings-<section>` (`general`, `context`, `personalization`, `apps`, `shortcuts`,
/// `labs`, `statistics`, `rewrite`, `diagnostics`; with `-end` scrolled to its end, with `-mid` its second block at the
/// top) the settings at that section, so a UI test run can take every step and section. The window process gets it in
/// `show` and in its inherited environment.

fn probe_step() -> Option<String> {
    std::env::var("WRITEPILOT_UI_STEP").ok().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty())
}

/// The size of one segment of `app.log`.
const APP_LOG_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// One JSON line in `<local data>/logs/app.log`. Holds stages, items and percents, never text the user typed.
fn log_line(app: &App, mut line: serde_json::Value) {
    write_log(&app.local, &mut line);
}

fn get_telemetry_status() -> writepilot_core::telemetry::Status {
    telemetry::status()
}

fn write_log(local: &Path, line: &mut serde_json::Value) {
    let dir = local.join("logs");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let unix_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    line["unix_ms"] = json!(unix_ms);
    telemetry::record(line);
    // 4 MiB per segment, as the Notepad trace (hint_trace.rs): a full segment moves to `app.previous.jsonl` whole,
    // so the log keeps at most about 8 MiB and every line stays a complete record.
    let _ = journal::append_bounded(&dir.join("app.log"), line, APP_LOG_MAX_BYTES);
}

/// The stage, the item and the whole percent: a new log line when one of them changes.
fn log_key(s: &FlowState) -> (Stage, Option<String>, Option<u8>) {
    (s.stage, s.progress.as_ref().map(|p| p.item.clone()), s.percent())
}

fn stage_line(s: &FlowState) -> serde_json::Value {
    json!({
        "event": "first_run",
        "stage": s.stage,
        "item": s.progress.as_ref().map(|p| p.item.clone()),
        "percent": s.percent(),
        "model": s.model,
        "accelerator": s.accelerator,
        "keeps_up": s.keeps_up,
        "download_next": s.download_next,
        "recommended": s.recommended,
        "pending": s.pending,
        "disk": s.disk,
        "switch_offer": s.switch_offer,
        "problem": s.problem,
        "user_choice_problem": s.user_choice_problem,
    })
}

/// The first run on its own thread, until the application ends.
fn start_first_run(shared: Shell, install: PathBuf, local: PathBuf) {
    std::thread::Builder::new()
        .name("first-run".into())
        .spawn(move || {
            let inner = actions::AppActions::new(&install, &local);
            let layout = Layout { libs: inner.libs(), models: inner.models() };
            // The choice of every round is kept for the loop of the suggestions.
            let mut actions = runtime_link::Recording::new(inner, shared.link.clone());
            let start = Instant::now();
            let mut flow = FirstRun::new(layout, Box::new(move || start.elapsed()));
            let control = shared.control.clone();
            let mut last_key = None;
            let mut was_ready = false;
            let mut publish = |s: &FlowState| {
                let ready = s.stage == Stage::Ready;
                if ready && !was_ready {
                    shared.link.model_ready();
                }
                was_ready = ready;
                let key = log_key(s);
                // Percent steps of a download are logged too, a UI test run uses them to know when to take a picture.
                if last_key.as_ref() != Some(&key) {
                    write_log(&local, &mut stage_line(s));
                    last_key = Some(key);
                }
                // The offer of a new recommendation and the recommendation seen in use, from the settings.
                let mut s = s.clone();
                let (seen, dismissed, user_chose) = {
                    let st = lock(&shared.settings);
                    (st.recommended_seen.clone(), st.recommended_dismissed.clone(), st.model.is_some())
                };
                let inputs = recommend::OfferInputs {
                    ready,
                    user_chose,
                    in_use: s.model.as_deref(),
                    recommended: s.recommended.as_deref(),
                    seen: seen.as_deref(),
                    dismissed: dismissed.as_deref(),
                };
                let (offer, next_seen) = (recommend::switch_offer(inputs), recommend::seen_after(inputs));
                s.switch_offer = offer;
                if next_seen != seen {
                    let _ = shared.save_settings(|x| x.recommended_seen = next_seen.clone());
                }
                *lock(&shared.state) = s;
                shared.version.fetch_add(1, Ordering::SeqCst);
            };
            firstrun::drive(&mut flow, &mut actions, &control, &mut publish);
        })
        .expect("cannot start the first-run thread");
}

/// Sends the state to the window and the tray icon when it changed, at most every [`EMIT_EVERY`] and
/// [`TRAY_EVERY`]. The tray objects live on the main thread: the changes go there ([`App::tray`]).
fn start_pump(app: App, shared: Shell) {
    std::thread::Builder::new()
        .name("state-pump".into())
        .spawn(move || {
            let (mut emitted, mut shown) = (0u64, 0u64);
            let mut offered = false;
            let mut last_tray = Instant::now().checked_sub(TRAY_EVERY).unwrap_or_else(Instant::now);
            let mut shown_line = String::new();
            let mut shown_percent: Option<u8> = None;
            let mut shown_recognizing = false;
            loop {
                std::thread::sleep(EMIT_EVERY);
                let version = shared.version.load(Ordering::SeqCst);
                if version != emitted {
                    let state = lock(&shared.state).clone();
                    // A new recommendation is offered once per start with the window, on its own screen;
                    // the settings show it at the top of General.
                    if state.switch_offer.is_some() && !offered {
                        offered = true;
                        open_window(&app);
                    }
                    app.emit("state", &state);
                    emitted = version;
                }
                if version != shown && last_tray.elapsed() >= TRAY_EVERY {
                    let state = lock(&shared.state).clone();
                    let line = firstrun::status_line(&state, shared.lang);
                    if line != shown_line {
                        let (text, tip) = (line.clone(), firstrun::tooltip(&state, shared.lang));
                        app.tray(move |t| {
                            t.status.set_text(&text);
                            let _ = t.icon.set_tooltip(Some(tip));
                        });
                        shown_line = line;
                    }
                    let percent = state.icon_percent();
                    if percent != shown_percent {
                        let recognizing = shown_recognizing;
                        app.tray(move |t| {
                            let icon = match percent {
                                Some(p) => tray_icon::Icon::from_rgba(tray::progress_icon(p), tray::SIZE, tray::SIZE).ok(),
                                None => t.plain_icon(recognizing),
                            };
                            let _ = t.icon.set_icon(icon);
                        });
                        shown_percent = percent;
                    }
                    shown = version;
                    last_tray = Instant::now();
                }
                // Screen recognition: the icon carries a mark while it runs; a download's ring goes first.
                let recognizing = shared.recognizing.load(Ordering::SeqCst);
                if recognizing != shown_recognizing {
                    shown_recognizing = recognizing;
                    if shown_percent.is_none() {
                        app.tray(move |t| {
                            let _ = t.icon.set_icon(t.plain_icon(recognizing));
                        });
                    }
                }
            }
        })
        .expect("cannot start the state pump");
}

/// The tray menu's commands (`muda` calls this on the main thread).
fn on_menu(app: &App, id: &str) {
    match id {
        "open" => open_window(app),
        "apply_update" => {
            if let Some(shared) = app.shared() {
                updater::apply(app, &shared.updater, "tray");
            }
        }
        "quit" => {
            native_crash::exit_intent(native_crash::ExitReason::Tray, 0);
            if let Some(shared) = app.shared() {
                shared.control.quit();
            }
            app.exit(0);
        }
        _ => {}
    }
}

/// Everything the start builds before the message loop; an error is a start without tray (logged, exit code 3).
/// `Ok(true)`: the wizard is to open.
fn start(app: &App) -> Result<bool, String> {
    let (data, local, install) = (app.data.clone(), app.local.clone(), app.install.clone());
    if let Err(error) = native_crash::install(&local) {
        write_log(&local, &mut json!({"event":"native_crash_observer", "available":false,"code":error.raw_os_error()}));
    }
    let settings_path = data.join(SETTINGS_FILE);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    // A first run gets the example Custom AI Instructions in the system language.
    let mut loaded = Settings::load_for_locale(&settings_path, now, &env::locale_tag());
    if let Some(b) = &loaded.broken {
        write_log(&local, &mut json!({"event": "settings_broken", "reason": b.reason, "moved_to": b.moved_to}));
    }
    // After the defaults replaced the settings file, no wizard when a catalog model is on disk.
    let models = Layout { libs: PathBuf::new(), models: local.join("models") };
    let model_on_disk = catalog::MODELS.iter().any(|m| writepilot_core::fetch::Item::model(&models, m).is_ready());
    let wizard_needed = loaded.wizard_needed(model_on_disk);
    if loaded.replaced.is_some() {
        write_log(&local, &mut json!({"event": "settings_replaced", "model_on_disk": model_on_disk, "wizard": wizard_needed}));
    }
    let settings_file = loaded.file;
    let settings = loaded.settings;
    // On, off, or paused while the user's choice is not known.
    telemetry::start(&local, settings.reports());
    let lang = settings.language.resolve(env::system_language());
    // The same places as `actions::AppActions::new`: the engine next to writepilot.exe, models in the local data.
    let paths = runtime_link::Paths { engine: install.join(actions::ENGINE_EXE), models: local.join("models"), data: data.clone() };
    let handle = app.clone();
    let shown = std::cell::Cell::new(false);
    let link = runtime_link::Link::new(paths, &settings, env::utc_offset_min(), move |e| {
        if let Some(line) = runtime_link::log_line(e, &shown) {
            log_line(&handle, line);
        }
        if let Some(w) = runtime_link::to_window(e) {
            rewrite_window::from_loop(&handle, w);
        }
        match e {
            RuntimeEvent::Recognizing(on) => {
                if let Some(shared) = handle.shared() {
                    shared.recognizing.store(*on, Ordering::SeqCst);
                }
            }
            // «Switch to a lighter model»: the link restarts the loop when the model changes
            RuntimeEvent::Battery { on_battery } => {
                if let Some(shared) = handle.shared() {
                    shared.link.battery(*on_battery);
                }
            }
            RuntimeEvent::IconClicked { app, domain } => open_app_settings(&handle, app, domain.as_deref()),
            RuntimeEvent::StripMoved { at } => {
                if let Some(shared) = handle.shared()
                    && let Err(error) = shared.save_strip_at(*at)
                {
                    log_line(&handle, serde_json::json!({"strip_place_not_saved": error}));
                }
            }
            _ => {}
        }
    });
    let shared: Shell = Arc::new(Shared {
        state: Mutex::new(FlowState::new()),
        version: AtomicU64::new(1),
        control: Arc::new(Control::new(settings.model.clone(), settings.download_asked, settings.download_model.clone())),
        settings: Mutex::new(settings),
        settings_file,
        lang,
        link,
        rewrite: rewrite_window::RewriteWindow::new(),
        recognizing: AtomicBool::new(false),
        open_app: Mutex::new(None),
        updater: updater::Updater::new(&install, &local),
    });
    app.set_shared(shared.clone());
    write_log(&local, &mut json!({"event": "start", "language": lang.code(), "version": updater::build().map(|b| b.version), "portable": shared.updater.portable()}));
    let _ = skills_config::load(app);

    let visible = lock(&shared.settings).show_status_item.0;
    let initial = FlowState::new();
    let registered = host::Tray::install(lang, &firstrun::status_line(&initial, lang), &firstrun::tooltip(&initial, lang), visible)?;
    write_log(&local, &mut json!({"event": "tray", "visible": visible, "registered": registered}));
    let menu_app = app.clone();
    tray_icon::menu::MenuEvent::set_event_handler(Some(move |e: tray_icon::menu::MenuEvent| on_menu(&menu_app, e.id.as_ref())));

    let pipe_app = app.clone();
    app.start_pipe(Arc::new(move |cmd: &str, args: serde_json::Value| commands::dispatch(&pipe_app, cmd, args)));
    app.warm_ui();
    rewrite_window::start_pump(app.clone());
    shared.rewrite.connect(shared.link.clone());
    // The suggestion window is made in the loop's thread, once per loop; the loop starts when the
    // model is ready.
    let handle = app.clone();
    shared.link.attach_view(move || runtime_link::WindowView::start(&handle));
    updater::start(app.clone(), shared.updater.clone());
    start_first_run(shared.clone(), install, local);
    start_pump(app.clone(), shared);
    Ok(wizard_needed)
}

fn main() {
    if let Some(code) = writepilot_runtime::preview_helper_from_args() {
        std::process::exit(code);
    }
    if let Some(code) = writepilot_runtime::console_identity_helper_from_args() {
        std::process::exit(code);
    }
    // The helper of an update replaces the files and ends; it never starts the application.
    if let Some(code) = updater::helper_from_args() {
        std::process::exit(code);
    }
    let install = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)).unwrap_or_default();
    // An update cut short is settled before anything else; a roll-back goes to a helper and this start ends.
    if let updater::AtStart::HandedOver = updater::at_start(&install, &updater::local_dir()) {
        std::process::exit(0);
    }
    // First: a second instance must end before it builds anything.
    if !host::single_instance() {
        std::process::exit(0);
    }
    let Some((data, local)) = host::data_dirs() else {
        write_log(&updater::local_dir(), &mut json!({"event": "start_error", "error": "the data folders are unknown"}));
        std::process::exit(3);
    };
    let app = App::new(install.clone(), data, local.clone());
    let started = host::create_window(&app).map_err(|e| e.to_string()).and_then(|_| start(&app));
    let wizard_needed = match started {
        Ok(wizard_needed) => wizard_needed,
        Err(e) => {
            // No tray: the only trace is the log of the local data directory.
            write_log(&local, &mut json!({"event": "start_error", "error": e}));
            std::process::exit(3);
        }
    };
    // The probe of the steps opens the window at its step even after the wizard (the settings sections).
    if wizard_needed || probe_step().is_some() {
        open_window(&app);
    }
    // The tray and the loop are up: a helper waiting for this new version may confirm it.
    updater::mark_ready(&install);
    let code = host::run();
    native_crash::exit_requested(code);
    app.quit_ui();
    if let Some(shared) = app.shared() {
        shared.link.shutdown();
    }
    native_crash::normal_exit();
    telemetry::finish();
    std::process::exit(code);
}
