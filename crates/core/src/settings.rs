//! Application settings: one JSON file in the application data directory.
//!
//! Only what the program needs now and what has a defined default: the interface language (English and
//! Russian), the model the user chose (a catalog model or an own `.gguf`; none lets the first-model rule
//! choose), whether the screen context is on (switched on at a step of the first-run wizard, so off until
//! then), «Use clipboard for context» (off), whether the wizard was finished, the suggestion
//! settings (`suggest`: keys, `Tab`, `Esc`, length, instructions, per-app and per-site rules, personalization,
//! Autocorrect, Labs, Battery) and the model of Rewrite (`cloud`: the local model unless the
//! user chose a cloud one). The key of a cloud provider is never in this file: only the path of
//! the user's file with it.
//!
//! A file of an older version without `suggest` (or without some of its fields) reads: what is missing takes its
//! default.
//!
//! The file is written to a temporary file next to it and renamed over it, so a crash never leaves half a file.
//! Fields this version does not know (written by a newer one) are kept on rewrite. A file that cannot be read as the
//! settings does not stop the program, and one wrong value does not cost the user the rest: the file
//! is read field by field over the defaults, a field (or one entry of a list) that does not read takes its default
//! and everything else stays; a nested structure with fields missing is not damage at all, they take their defaults.
//! When something had to be reset, the file as it was is copied aside (`settings.json.broken-<unix seconds>`), so
//! nothing the user had is silently overwritten, and the repaired settings are written over it through a temporary
//! file: the settings file is never missing on the way. A file that is not a JSON object gives the defaults and is
//! copied aside the same way, and the defaults are written over it.
//!
//! A file that could not be read (an I/O error after a few tries) is most likely damaged too and is handled as one:
//! it is kept aside, by a copy, a hard link or a move, and the defaults are written in its place. If
//! it can be neither kept aside nor replaced at the start, the defaults are this run's in memory and the first save
//! tries again to keep it aside ([`SettingsFile`]); a save writes even when that still fails.
//!
//! The choice about technical reports is never guessed: a repaired file does not take the reports
//! switch from the damaged one: it carries the marker `remote_diagnostics_unconfirmed`, which pauses the reports until
//! the user saves the switch. A missing file next to a kept damaged copy is not a first run: it is replaced the same
//! way.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::catalog::ModelSource;
use crate::cloud::CloudSettings;
use crate::suggest;
use crate::telemetry::Reports;

/// File name of the settings in the application data directory.
pub const SETTINGS_FILE: &str = "settings.json";

/// Interface language. `System` follows the language of Windows: Russian when it is Russian, Simplified
/// Chinese when it is Chinese, otherwise English. A version without `zh` reads it as `System`: an
/// unknown value of a field takes its default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    #[default]
    System,
    En,
    Ru,
    Zh,
}

impl Language {
    /// The language to show: `windows` is [`Language::of_windows`] of the user interface language of Windows.
    pub fn resolve(self, windows: Language) -> Language {
        match self {
            Language::System => windows,
            other => other,
        }
    }

    /// The interface language for a Windows language tag (`zh-CN`, `zh-TW`, `ru-RU`, `en-US`): Chinese and Russian by
    /// the primary subtag, anything else English. Never `System`.
    pub fn of_windows(tag: &str) -> Language {
        match tag.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase().as_str() {
            "ru" => Language::Ru,
            "zh" => Language::Zh,
            _ => Language::En,
        }
    }

    /// The code of a resolved language for the windows and the log: `ru`, `zh` or `en`.
    pub fn code(self) -> &'static str {
        match self {
            Language::Ru => "ru",
            Language::Zh => "zh",
            Language::En | Language::System => "en",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub language: Language,
    /// The model the user chose; `None` lets the program choose by itself.
    pub model: Option<ModelSource>,
    /// Screen context: off until the user switches it on at the wizard step or in the settings.
    pub screen_context: bool,
    /// None migrates the previous paired screen switch; explicit values are independent.
    pub improve_positioning: Option<bool>,
    pub show_status_item: AutoUpdate,
    /// «Use clipboard for context»: off by default, the clipboard is read in memory only.
    pub clipboard_context: bool,
    /// The first-run wizard was gone through to the end; until then it opens by itself at start.
    pub wizard_done: bool,
    /// The settings of the suggestion logic (`suggest::Settings`): what the settings window changes and the
    /// main-process loop runs with.
    pub suggest: suggest::Settings,
    /// Local spelling exceptions shared by every app; Translate matches each entry's result language.
    pub spellcheck_words: crate::spelling::Words,
    /// The model of Rewrite: local by default; a cloud model the user chose with its consent.
    pub cloud: CloudSettings,
    /// The recommended model the program last ran while choosing by itself, and the recommendation the user answered
    /// «Not now» to: when to offer a new recommendation ([`crate::recommend::switch_offer`]).
    pub recommended_seen: Option<String>,
    pub recommended_dismissed: Option<String>,
    /// The user asked for a model download (the button «Download the model»): the first run downloads without
    /// asking again.
    pub download_asked: bool,
    /// The model of the user's choice whose button «Download (size)» was pressed: it downloads, also after a restart.
    pub download_model: Option<String>,
    /// «Update automatically» of the portable version: on by default.
    pub auto_update: AutoUpdate,
    /// Technical reports to the project's report server; on by default.
    /// Text, clipboard, screenshots, memory dumps and arbitrary strings are excluded by a closed schema.
    pub remote_diagnostics: AutoUpdate,
    /// The user's choice about technical reports is not known: the file was replaced after damage,
    /// so `remote_diagnostics` is a default nobody chose. While set, reports are paused; only an explicit save of the
    /// switch clears it. Absent from a file where it is not set.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub remote_diagnostics_unconfirmed: bool,
    /// Where the user dragged the suggestion strip: its panel's top-left corner, physical screen pixels. `None` (and a file
    /// without the field): the strip hangs at the caret. Kept when no monitor holds the point (the strip is at the
    /// caret until one does); cleared only by «Return the strip to the cursor».
    pub strip_at: Option<StripAt>,
    /// Fields this version does not know: kept as they are and written back.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A point on the screen in physical pixels (the virtual screen of all monitors).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StripAt {
    pub x: i32,
    pub y: i32,
}

/// Validated top-level edits from the settings window, independent of any settings snapshot.
/// Parse before acquiring the settings lock; apply to the latest value inside the save transaction.
/// An absent field is unchanged. A present null is invalid: fields parse as their concrete types,
/// rather than deserializing `Option<T>`. `suggest` retains its whole-object replacement contract.
#[derive(Default)]
pub struct EditablePatch {
    language: Option<Language>,
    screen_context: Option<bool>,
    improve_positioning: Option<bool>,
    show_status_item: Option<AutoUpdate>,
    clipboard_context: Option<bool>,
    suggest: Option<suggest::Settings>,
    auto_update: Option<AutoUpdate>,
    remote_diagnostics: Option<AutoUpdate>,
}

impl EditablePatch {
    pub fn parse(patch: Map<String, Value>) -> Result<Self, String> {
        fn field<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, String> {
            serde_json::from_value(value).map_err(|e| format!("not valid settings: {e}"))
        }
        let mut change = Self::default();
        for (key, value) in patch {
            match key.as_str() {
                "language" => change.language = Some(field(value)?),
                "screen_context" => change.screen_context = Some(field(value)?),
                "improve_positioning" => change.improve_positioning = Some(field(value)?),
                "show_status_item" => change.show_status_item = Some(field(value)?),
                "clipboard_context" => change.clipboard_context = Some(field(value)?),
                "suggest" => {
                    let suggest: suggest::Settings = field(value)?;
                    if let Some(problem) = suggest.bindings.rewrite.and_then(crate::keys::rewrite_key_problem) {
                        return Err(format!("this key cannot be the Rewrite key: {}", problem.code()));
                    }
                    change.suggest = Some(suggest);
                }
                "auto_update" => change.auto_update = Some(field(value)?),
                "remote_diagnostics" => change.remote_diagnostics = Some(field(value)?),
                _ => return Err(format!("the setting {key} is not changed here")),
            }
        }
        Ok(change)
    }

    pub fn apply(self, current: &mut Settings) {
        if let Some(value) = self.language { current.language = value; }
        if let Some(value) = self.screen_context {
            if current.improve_positioning.is_none() { current.improve_positioning = Some(current.screen_context); }
            current.screen_context = value;
        }
        if let Some(value) = self.improve_positioning { current.improve_positioning = Some(value); }
        if let Some(value) = self.show_status_item { current.show_status_item = value; }
        if let Some(value) = self.clipboard_context { current.clipboard_context = value; }
        if let Some(value) = self.suggest { current.suggest = value; }
        if let Some(value) = self.auto_update { current.auto_update = value; }
        if let Some(value) = self.remote_diagnostics {
            // the user's explicit choice, either way, ends a pause after a repair
            current.remote_diagnostics = value;
            current.remote_diagnostics_unconfirmed = false;
        }
    }
}

/// A flag that is on when the file does not have it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AutoUpdate(pub bool);

impl Default for AutoUpdate {
    fn default() -> Self {
        AutoUpdate(true)
    }
}

/// What the start found in the settings file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// No file, and no trace of an earlier repair next to it.
    FirstRun,
    Read,
    /// The file was damaged, could not be read even after a few tries, or was missing next to a kept damaged copy:
    /// its replacement was written (or, when even that failed, its settings are this run's, in memory).
    Damaged,
}

/// What [`Settings::load`] found.
#[derive(Debug)]
pub struct Loaded {
    pub settings: Settings,
    pub found: Found,
    /// The file was there but could not be read as settings, whole or in part: why (with the names of the fields that
    /// took their defaults), and where it was moved (`None` if the move failed too: it is then left in place and will
    /// be overwritten by the next save).
    pub broken: Option<Broken>,
    /// Where this run saves the settings.
    pub file: SettingsFile,
    /// The defaults took the place of the whole file (it could not be read, was not settings at all, or was missing next
    /// to a copy kept aside): whether the replacement is on disk now. `None` for a file read whole or in part and for a
    /// first run.
    pub replaced: Option<bool>,
}

impl Loaded {
    /// Whether the first-run wizard opens at this start (after the settings file
    /// was replaced, no wizard if the model is there). After a replacement with a catalog model ready on disk
    /// (`model_on_disk`) the program works at once with the defaults and the model its rules choose: the wizard counts
    /// as done in memory and, when the replacement is on disk, in the file, so the next start sees the same. Without a
    /// model on disk, at a first run and for a file read as usual nothing changes.
    pub fn wizard_needed(&mut self, model_on_disk: bool) -> bool {
        if let Some(on_disk) = self.replaced
            && model_on_disk
            && !self.settings.wizard_done
        {
            self.settings.wizard_done = true;
            if on_disk {
                let _ = self.file.save(&self.settings);
            }
        }
        !self.settings.wizard_done
    }
}

#[derive(Debug)]
pub struct Broken {
    pub reason: String,
    pub moved_to: Option<PathBuf>,
}

fn reads(v: &Value) -> bool {
    serde_json::from_value::<Settings>(v.clone()).is_ok()
}

fn slot<'a>(root: &'a mut Value, path: &[String]) -> Option<&'a mut Map<String, Value>> {
    path.iter().try_fold(root, |v, key| v.get_mut(key))?.as_object_mut()
}

/// A key (`suggest.bindings.*`, the `key` of a Labs feature) is one value: half of it from the file and half from the
/// default would be a key nobody chose, so it is reset whole.
fn whole(path: &[String], key: &str) -> bool {
    key == "key" || path.last().is_some_and(|p| p == "bindings")
}

/// Puts the fields of `file` (the object at `path` of the settings file) over the same object of `root`, which reads
/// as settings before and after. A value that does not read is tried by parts (the fields of an object, the entries
/// of a list); what still does not read keeps what `root` had, and its name goes to `reset`.
fn overlay(root: &mut Value, path: &mut Vec<String>, file: &Map<String, Value>, reset: &mut Vec<String>) {
    for (key, value) in file {
        let Some(old) = slot(root, path).map(|m| m.insert(key.clone(), value.clone())) else { return };
        if reads(root) {
            continue;
        }
        let restore = |root: &mut Value, old: Option<Value>| {
            if let Some(m) = slot(root, path) {
                match old {
                    Some(v) => m.insert(key.clone(), v),
                    None => m.remove(key),
                };
            }
        };
        let name = || path.iter().chain([key]).cloned().collect::<Vec<_>>().join(".");
        match (value, &old) {
            (Value::Object(fields), Some(Value::Object(_))) if !whole(path, key) => {
                restore(root, old);
                path.push(key.clone());
                overlay(root, path, fields, reset);
                path.pop();
            }
            (Value::Array(entries), Some(Value::Array(_))) => {
                let mut kept = Vec::new();
                for (i, entry) in entries.iter().enumerate() {
                    kept.push(entry.clone());
                    if let Some(m) = slot(root, path) {
                        m.insert(key.clone(), Value::Array(kept.clone()));
                    }
                    if !reads(root) {
                        kept.pop();
                        reset.push(format!("{}[{i}]", name()));
                    }
                }
                if let Some(m) = slot(root, path) {
                    m.insert(key.clone(), Value::Array(kept));
                }
                if !reads(root) {
                    reset.push(name());
                    restore(root, old);
                }
            }
            _ => {
                reset.push(name());
                restore(root, old);
            }
        }
    }
}

/// How many times the start tries to read an existing settings file, and the pause between tries: a file held for a
/// moment (an antivirus scan, a backup) must not count as unreadable.
const READ_TRIES: u32 = 5;
const READ_PAUSE: std::time::Duration = std::time::Duration::from_millis(60);

/// Reads with `read` up to `tries` times; a missing file is final at once.
fn read_patiently(mut read: impl FnMut() -> io::Result<Vec<u8>>, tries: u32, pause: std::time::Duration) -> io::Result<Vec<u8>> {
    let mut attempt = 1;
    loop {
        match read() {
            Err(e) if e.kind() != io::ErrorKind::NotFound && attempt < tries => {
                attempt += 1;
                std::thread::sleep(pause);
            }
            other => return other,
        }
    }
}

/// A damaged copy kept next to the settings file (`settings.json.broken-…`): the file was there before.
fn repair_trace(path: &Path) -> bool {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return false };
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let prefix = format!("{}.broken-", name.to_string_lossy());
    fs::read_dir(dir).is_ok_and(|entries| entries.flatten().any(|e| e.file_name().to_string_lossy().starts_with(&prefix)))
}

/// The settings that replace a damaged file. The reports choice is not taken from it: the switch is
/// written off with the marker, so a build that does not know the marker reads «off», and this one reads the marker
/// as a pause. «Update automatically» is kept only when the damaged file had the field and it read
/// (`auto_update_read`); otherwise the user's choice is unknown and the replacement has it off, so no update is
/// installed without a press until the user switches it on; the check and the download run anyway.
fn unconfirmed(settings: Settings, auto_update_read: bool) -> Settings {
    let auto_update = if auto_update_read { settings.auto_update } else { AutoUpdate(false) };
    Settings { remote_diagnostics: AutoUpdate(false), remote_diagnostics_unconfirmed: true, auto_update, ..settings }
}

/// The settings of a file that is a JSON object but does not read whole: every field that reads, the defaults for the
/// rest, and the names of what was reset (empty when fields were only missing).
fn salvage(file: &Map<String, Value>) -> Option<(Settings, Vec<String>)> {
    let mut root = serde_json::to_value(Settings::default()).ok()?;
    let mut reset = Vec::new();
    overlay(&mut root, &mut Vec::new(), file, &mut reset);
    Some((serde_json::from_value(root).ok()?, reset))
}

impl Settings {
    pub fn positioning_enabled(&self) -> bool { self.improve_positioning.unwrap_or(self.screen_context) }

    /// The mode of technical reports these settings give.
    pub fn reports(&self) -> Reports {
        if self.remote_diagnostics_unconfirmed { Reports::Paused } else { self.remote_diagnostics.0.into() }
    }

    /// Reads the settings from `path`. A missing file or directory gives the defaults; a damaged or unreadable one
    /// gives the defaults and is kept aside (see the module documentation). `now_unix_s` names the copy.
    pub fn load(path: &Path, now_unix_s: u64) -> Loaded {
        Settings::load_with(path, now_unix_s, READ_TRIES, READ_PAUSE)
    }

    fn load_with(path: &Path, now_unix_s: u64, tries: u32, pause: std::time::Duration) -> Loaded {
        // A temporary file left by an earlier run that stopped between writing and renaming it is never the settings:
        // it goes (the program runs once, so no save of another run is writing it now).
        let _ = fs::remove_file(temporary_name(path));
        let loaded = |settings, found, broken| Loaded { settings, found, broken, file: SettingsFile::new(path.to_path_buf()), replaced: None };
        let bytes = match read_patiently(|| fs::read(path), tries, pause) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if !repair_trace(path) {
                    return loaded(Settings::default(), Found::FirstRun, None);
                }
                let settings = unconfirmed(Settings::default(), false);
                let written = settings.save(path).is_ok();
                let reason = "the file is missing next to a damaged copy kept aside".to_string();
                let mut result = loaded(settings, Found::Damaged, Some(Broken { reason, moved_to: None }));
                result.replaced = Some(written);
                return result;
            }
            Err(e) => {
                // Unreadable (locked, no access) even after a few tries: most likely damaged, so handled as damaged.
                // Kept aside if anything can keep it, and the defaults written in its place.
                let settings = unconfirmed(Settings::default(), false);
                let (moved_to, written) = keep_aside_and_write(&settings, path, now_unix_s);
                let mut result = loaded(settings, Found::Damaged, None);
                result.replaced = Some(written.is_ok());
                if moved_to.is_none() && written.is_err() {
                    // neither kept nor replaced: the first save tries again to keep it aside before it writes
                    result.file.unkept = Mutex::new(Some(now_unix_s));
                }
                result.broken = Some(Broken { reason: format!("cannot read: {e}"), moved_to });
                return result;
            }
        };
        match serde_json::from_slice::<Settings>(&bytes) {
            Ok(settings) => loaded(settings, Found::Read, None),
            Err(e) => {
                let file = serde_json::from_slice::<Map<String, Value>>(&bytes).ok();
                let kept = file.as_ref().and_then(salvage).map(|(settings, reset)| {
                    let had = file.as_ref().is_some_and(|f| f.contains_key("auto_update"));
                    (settings, had && !reset.iter().any(|r| r == "auto_update"), reset)
                });
                if let Some((settings, auto_update_read, reset)) = kept {
                    if reset.is_empty() {
                        // only fields missing inside a nested structure: they took their defaults
                        return loaded(settings, Found::Read, None);
                    }
                    let reason = format!("not valid settings: {e}; took the defaults: {}", reset.join(", "));
                    let settings = unconfirmed(settings, auto_update_read);
                    let moved_to = copy_aside(path, now_unix_s).ok();
                    write_in_place(&settings, path, moved_to.as_deref());
                    return loaded(settings, Found::Damaged, Some(Broken { reason, moved_to }));
                }
                let reason = if bytes.iter().all(u8::is_ascii_whitespace) { "the file is empty".to_string() } else { format!("not valid settings: {e}") };
                let moved_to = copy_aside(path, now_unix_s).ok();
                let settings = unconfirmed(Settings::default(), false);
                let written = write_in_place(&settings, path, moved_to.as_deref());
                let mut result = loaded(settings, Found::Damaged, Some(Broken { reason, moved_to }));
                result.replaced = Some(written);
                result
            }
        }
    }

    /// [`Settings::load`] for the first start: when there is no settings file yet, «Custom AI Instructions» get the
    /// example for the system's language tag (`ru-RU`, `en-US`), the same text «Reset to
    /// Default» gives. An existing file is read as it is, an empty field there stays empty.
    pub fn load_for_locale(path: &Path, now_unix_s: u64, locale_tag: &str) -> Loaded {
        let mut loaded = Settings::load(path, now_unix_s);
        if loaded.found == Found::FirstRun {
            loaded.settings.suggest.instructions = crate::personal::instructions::default_for_locale(locale_tag);
        }
        loaded
    }

    /// Writes the settings to `path` through a temporary file and a rename; creates the directory if needed. A rename
    /// that fails (the file is kept busy by another program) removes the temporary file: nothing is left next to it.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let tmp = self.write_temporary(path)?;
        fs::rename(&tmp, path).inspect_err(|_| { let _ = fs::remove_file(&tmp); })
    }

    /// Writes the settings to the temporary file next to `path` (creating the directory if needed) and returns it; a
    /// write that fails half way removes it.
    fn write_temporary(&self, path: &Path) -> io::Result<PathBuf> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec_pretty(self).map_err(io::Error::other)?;
        let tmp = temporary_name(path);
        let written = fs::File::create(&tmp).and_then(|mut f| {
            f.write_all(&json)?;
            f.sync_all()
        });
        match written {
            Ok(()) => Ok(tmp),
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                Err(e)
            }
        }
    }
}

/// The temporary file a save writes before renaming it over the settings file: `<file>.tmp`.
fn temporary_name(path: &Path) -> PathBuf {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    PathBuf::from(tmp)
}

/// The settings file of this run: every save of the program goes through it.
#[derive(Debug)]
pub struct SettingsFile {
    path: PathBuf,
    /// The start could neither read the file, nor keep it aside, nor write its replacement: the time
    /// of that start, which names the copy the next save tries to keep before it writes.
    unkept: Mutex<Option<u64>>,
}

impl SettingsFile {
    pub fn new(path: PathBuf) -> Self {
        SettingsFile { path, unkept: Mutex::new(None) }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Writes the settings. After a start that could neither keep the unreadable file aside nor replace it, a save
    /// first tries again to keep it aside, until it is kept or overwritten; it writes even when that still fails.
    pub fn save(&self, settings: &Settings) -> io::Result<()> {
        let mut unkept = self.unkept.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(now_unix_s) = *unkept else { return settings.save(&self.path) };
        let (kept, written) = keep_aside_and_write(settings, &self.path, now_unix_s);
        if kept.is_some() || written.is_ok() {
            *unkept = None;
        }
        written
    }
}

/// Keeps an unreadable settings file aside and writes `settings` in its place. Kept by a copy, else by
/// a hard link (a second name of the same file: nothing has to be read), else by a move made right before the
/// replacement is renamed in; only after a move is the settings file missing, for the moment between the two renames,
/// and a start then finds the copy aside and does not take it for a first run. When nothing keeps it, the replacement
/// is written over it all the same: the file is overwritten. An original already kept aside (the same
/// file, or the same content) is not kept a second time: a replacement that keeps failing, the file being busy, does
/// not add a copy at every start. Returns where it was kept and how the write went.
fn keep_aside_and_write(settings: &Settings, path: &Path, now_unix_s: u64) -> (Option<PathBuf>, io::Result<()>) {
    keep_aside_and_write_by(settings, path, now_unix_s, [&copy_aside, &link_aside], &mut |p| settings.save(p))
}

/// What a way of keeping the original aside looks like: [`copy_aside`], [`link_aside`].
type KeepAside<'a> = &'a dyn Fn(&Path, u64) -> io::Result<PathBuf>;

/// [`keep_aside_and_write`] with its two ways that leave the settings file in place, and the write over it, given.
fn keep_aside_and_write_by(settings: &Settings, path: &Path, now_unix_s: u64, [copy, link]: [KeepAside; 2],
    save: &mut dyn FnMut(&Path) -> io::Result<()>) -> (Option<PathBuf>, io::Result<()>) {
    if let Some(kept) = kept_already(path) {
        return (Some(kept), save(path));
    }
    if let Ok(kept) = copy(path, now_unix_s).or_else(|_| link(path, now_unix_s)) {
        return (Some(kept), save(path));
    }
    let tmp = match settings.write_temporary(path) {
        Ok(tmp) => tmp,
        Err(e) => return (None, Err(e)),
    };
    let target = aside_name(path, now_unix_s);
    let kept = fs::rename(path, &target).ok().map(|()| target);
    let written = fs::rename(&tmp, path);
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    (kept, written)
}

/// Writes the settings that replaced a damaged file: the file as it was is kept aside, and without
/// this write the next start would find the damaged file again. When the damaged file could not be copied aside
/// nothing is written, so it is never overwritten.
fn write_in_place(settings: &Settings, path: &Path, moved_to: Option<&Path>) -> bool {
    moved_to.is_some() && settings.save(path).is_ok()
}

/// The free name for a copy of the settings file aside: `<file>.broken-<unix seconds>`, with `-<n>` if that is taken.
fn aside_name(path: &Path, now_unix_s: u64) -> PathBuf {
    let base = format!("{}.broken-{now_unix_s}", path.as_os_str().to_string_lossy());
    let mut target = PathBuf::from(&base);
    let mut n = 1;
    while fs::symlink_metadata(&target).is_ok() {
        target = PathBuf::from(format!("{base}-{n}"));
        n += 1;
    }
    target
}

/// Copies a damaged settings file aside ([`aside_name`]); the file itself stays until its replacement is renamed over
/// it. A copy that failed half way is removed.
fn copy_aside(path: &Path, now_unix_s: u64) -> io::Result<PathBuf> {
    let target = aside_name(path, now_unix_s);
    if let Err(e) = fs::copy(path, &target) {
        let _ = fs::remove_file(&target);
        return Err(e);
    }
    Ok(target)
}

/// A file kept aside earlier (`<file>.broken-…`) that holds this very original: the same file (a hard link), or the
/// same content.
fn kept_already(path: &Path) -> Option<PathBuf> {
    let (dir, name) = (path.parent()?, path.file_name()?);
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let prefix = format!("{}.broken-", name.to_string_lossy());
    fs::read_dir(dir).ok()?.flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .map(|e| e.path())
        .find(|aside| same_original(path, aside))
}

/// `aside` holds what `path` holds. Where neither content can be read (a file kept busy by another program), the same
/// size and time of the last change stand for it: a hard link shares them, and so does a copy made by Windows.
fn same_original(path: &Path, aside: &Path) -> bool {
    let (Ok(a), Ok(b)) = (fs::metadata(path), fs::metadata(aside)) else { return false };
    if !a.is_file() || !b.is_file() { return false; }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (a.dev(), a.ino()) == (b.dev(), b.ino()) { return true; }
    }
    match (fs::read(path), fs::read(aside)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a.len() == b.len() && matches!((a.modified(), b.modified()), (Ok(x), Ok(y)) if x == y),
    }
}

/// Gives the settings file a second name aside ([`aside_name`]): its content is kept without reading it.
fn link_aside(path: &Path, now_unix_s: u64) -> io::Result<PathBuf> {
    let target = aside_name(path, now_unix_s);
    fs::hard_link(path, &target)?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_unknown_update_choice_checks_and_downloads_but_does_not_install_by_itself() {
        // the damaged file did not say «Update automatically»
        let auto = unconfirmed(Settings::default(), false).auto_update.0;
        let idle = crate::update::IDLE_BEFORE_APPLY;
        assert_eq!(crate::update::timer_step(auto, true, true, idle), crate::update::TimerStep { check: true, install: false });
        assert_eq!(crate::update::timer_step(auto, true, false, idle), crate::update::TimerStep { check: true, install: false });
        // the field was there and read on
        let kept = unconfirmed(Settings { auto_update: AutoUpdate(true), ..Settings::default() }, true).auto_update.0;
        assert_eq!(crate::update::timer_step(kept, false, true, idle), crate::update::TimerStep { check: false, install: true });
    }

    use super::*;

    const NOW: u64 = 1_794_441_600;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("writepilot-settings-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn files(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    fn patch_map(value: Value) -> Map<String, Value> { value.as_object().unwrap().clone() }

    /// The settings without the reports choice (the switch and the marker of an unconfirmed choice) and without
    /// «Update automatically»: after damage these are not taken from the file when it does not say them
    /// (checked by their own tests); the tests of repair compare everything else.
    fn without_reports_choice(settings: Settings) -> Settings {
        Settings { remote_diagnostics: AutoUpdate::default(), remote_diagnostics_unconfirmed: false, auto_update: AutoUpdate::default(), ..settings }
    }

    #[test]
    fn a_file_without_the_rewrite_profile_switch_keeps_the_profile_out_of_rewrite() {
        // The switch is off by default, and a file of an earlier version (no field) reads it off.
        assert!(!Settings::default().suggest.rewrite_profile);
        let old: Settings = serde_json::from_str(r#"{"suggest":{"record":true,"personalize":"strong"}}"#).unwrap();
        assert!(old.suggest.record && !old.suggest.rewrite_profile);
        let on: Settings = serde_json::from_str(r#"{"suggest":{"rewrite_profile":true}}"#).unwrap();
        assert!(on.suggest.rewrite_profile);
        assert_eq!(serde_json::to_value(&on).unwrap()["suggest"]["rewrite_profile"], Value::Bool(true), "written back");
    }

    #[test]
    fn the_settings_window_cannot_save_an_unusable_rewrite_key() {
        let with_rewrite = |key: Value| {
            let mut suggest = serde_json::to_value(suggest::Settings::default()).unwrap();
            suggest["bindings"]["rewrite"] = key;
            patch_map(serde_json::json!({ "suggest": suggest }))
        };
        let mods = |ctrl: bool, alt: bool| serde_json::json!({"ctrl": ctrl, "alt": alt, "shift": false, "win": false});
        let mut settings = Settings::default();
        // Ctrl+Alt+R (0x13) is a usable key and is saved
        EditablePatch::parse(with_rewrite(serde_json::json!({"scan": 0x13, "mods": mods(true, true)}))).unwrap().apply(&mut settings);
        assert_eq!(settings.suggest.bindings.rewrite, Some(crate::keys::Chord::new(0x13, crate::keys::CTRL_ALT)));
        // unassigned is allowed too
        EditablePatch::parse(with_rewrite(Value::Null)).unwrap().apply(&mut settings);
        assert_eq!(settings.suggest.bindings.rewrite, None);
        // a plain letter would take typing, Ctrl+C copying
        for key in [serde_json::json!({"scan": 0x20, "mods": mods(false, false)}), serde_json::json!({"scan": 0x2E, "mods": mods(true, false)})] {
            let error = EditablePatch::parse(with_rewrite(key.clone())).err().unwrap_or_else(|| panic!("{key} accepted"));
            assert!(error.contains("Rewrite key"), "{error}");
        }
    }

    #[test]
    fn positioning_migrates_screen_choice_and_then_changes_independently() {
        let mut legacy: Settings = serde_json::from_value(serde_json::json!({"screen_context":true})).unwrap();
        assert!(legacy.positioning_enabled());
        EditablePatch::parse(patch_map(serde_json::json!({"screen_context":false}))).unwrap().apply(&mut legacy);
        assert!(!legacy.screen_context);
        assert!(legacy.positioning_enabled(), "OCR switch must not turn off existing positioning");
        EditablePatch::parse(patch_map(serde_json::json!({"improve_positioning":false,"screen_context":true}))).unwrap().apply(&mut legacy);
        assert!(legacy.screen_context);
        assert!(!legacy.positioning_enabled());
        let saved = serde_json::to_value(&legacy).unwrap();
        let loaded: Settings = serde_json::from_value(saved).unwrap();
        assert!(!loaded.positioning_enabled());
        assert!(EditablePatch::parse(patch_map(serde_json::json!({"improve_positioning":null}))).is_err());
    }

    /// The strip's dragged place is saved and read back; a file without it (every file before 2026-11-20) has none.
    #[test]
    fn strip_place_is_saved_and_a_file_without_it_has_none() {
        let d = dir("strip-at");
        let path = d.join("settings.json");
        let s = Settings { strip_at: Some(StripAt { x: -1700, y: 950 }), ..Settings::default() };
        s.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"strip_at\"") && text.contains("-1700") && text.contains("950"), "{text}");
        assert_eq!(Settings::load(&path, NOW).settings.strip_at, Some(StripAt { x: -1700, y: 950 }));
        fs::write(&path, r#"{"wizard_done":true}"#).unwrap();
        let old = Settings::load(&path, NOW);
        assert!(old.broken.is_none());
        assert_eq!((old.settings.strip_at, old.settings.wizard_done), (None, true));
        // an edit from the settings window keeps the dragged place
        let mut kept = s.clone();
        EditablePatch::parse(patch_map(serde_json::json!({"language":"ru"}))).unwrap().apply(&mut kept);
        assert_eq!(kept.strip_at, s.strip_at);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn editable_patch_preserves_intervening_dictionary_consent_model_and_unpatched_edits() {
        let mut before = Settings { language: Language::En, model: Some(ModelSource::Catalog { id: "old-model".into() }), ..Settings::default() };
        before.cloud.choose_cloud(crate::cloud::Provider::OpenAi, "", "synthetic-model", PathBuf::from("synthetic-key-file"));
        let patch = EditablePatch::parse(patch_map(serde_json::json!({"language":"ru"}))).unwrap();
        // These independent commands finish after patch validation but before save_settings takes its lock.
        let mut latest = before;
        latest.spellcheck_words.set("брейншторм", true).unwrap();
        latest.cloud.choose_local();
        latest.model = Some(ModelSource::Catalog { id: "new-model".into() });
        latest.wizard_done = true;
        latest.suggest.instructions = "A later independent instruction".into();
        latest.extra.insert("future_field".into(), serde_json::json!("later value"));
        let mut expected = latest.clone(); expected.language = Language::Ru;
        patch.apply(&mut latest);
        assert!(latest.spellcheck_words.contains("брейншторм"), "a settings patch must not erase an independently saved dictionary entry");
        assert!(!latest.cloud.has_consent(), "a settings patch must not restore withdrawn cloud consent");
        assert_eq!(latest, expected);
    }

    #[test]
    fn editable_patch_applies_the_six_typed_fields_and_keeps_whole_suggest_contract() {
        let mut settings = Settings { suggest: changed_suggest(), wizard_done: true, ..Settings::default() };
        settings.spellcheck_words.set("Rust", true).unwrap();
        let expected_words = settings.spellcheck_words.clone();
        let patch = EditablePatch::parse(patch_map(serde_json::json!({
            "language":"en", "screen_context":true, "clipboard_context":true,
            "suggest":{}, "auto_update":false, "remote_diagnostics":false
        }))).unwrap();
        patch.apply(&mut settings);
        assert_eq!((settings.language, settings.screen_context, settings.clipboard_context), (Language::En, true, true));
        assert_eq!(settings.suggest, suggest::Settings::default(), "suggest remains one complete replacement, including its existing defaults");
        assert_eq!((settings.auto_update, settings.remote_diagnostics), (AutoUpdate(false), AutoUpdate(false)));
        assert_eq!(settings.spellcheck_words, expected_words); assert!(settings.wizard_done);
        let unchanged = settings.clone();
        EditablePatch::parse(Map::new()).unwrap().apply(&mut settings);
        assert_eq!(settings, unchanged, "an empty patch changes no fields");
    }

    #[test]
    fn editable_patch_rejects_null_wrong_types_and_noneditable_fields_without_mutation() {
        let settings = Settings { language: Language::En, suggest: changed_suggest(), ..Settings::default() };
        let mut invalid = Vec::new();
        for key in ["language", "screen_context", "clipboard_context", "suggest", "auto_update", "remote_diagnostics",
                    "model", "cloud", "spellcheck_words", "wizard_done", "unknown", "download_asked"] {
            let mut fields = patch_map(serde_json::json!({"language":"ru"})); fields.insert(key.into(), Value::Null); invalid.push(fields);
        }
        for value in [serde_json::json!({"language":"other"}), serde_json::json!({"screen_context":"true"}),
                      serde_json::json!({"clipboard_context":1}), serde_json::json!({"suggest":{"record":null}}),
                      serde_json::json!({"auto_update":[]}), serde_json::json!({"remote_diagnostics":{}})] {
            invalid.push(patch_map(value));
        }
        for fields in invalid {
            let mut current = settings.clone();
            let result = EditablePatch::parse(fields);
            assert!(result.is_err(), "invalid requests must fail before entering a save transaction");
            if let Ok(patch) = result { patch.apply(&mut current); }
            assert_eq!(current, settings);
        }
    }

    #[test]
    fn defaults_are_the_documented_ones() {
        let s = Settings::default();
        assert_eq!((s.language, s.model.clone(), s.screen_context, s.clipboard_context, s.wizard_done), (Language::System, None, false, false, false));
        assert!(!s.cloud.cloud_chosen(), "Rewrite uses the local model by default");
        assert_eq!(s.suggest, suggest::Settings::default());
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["language"], "system");
        assert_eq!(v["model"], Value::Null);
        assert_eq!(v["screen_context"], false);
        assert_eq!(v["wizard_done"], false);
        assert_eq!(v["clipboard_context"], false);
        assert_eq!(v["auto_update"], true, "updates of the portable version are on by default");
        let without: Settings = serde_json::from_value(serde_json::json!({"wizard_done": true})).unwrap();
        assert_eq!(without.auto_update, AutoUpdate(true));
        let off: Settings = serde_json::from_value(serde_json::json!({"auto_update": false})).unwrap();
        assert_eq!(off.auto_update, AutoUpdate(false));
        assert_eq!(v["cloud"]["enabled"], false);
        assert_eq!(v["cloud"]["key_file"], Value::Null);
        // The defaults as they go to the file.
        assert_eq!(
            v["suggest"],
            serde_json::json!({
                "bindings": {
                    "accept_word": {"scan": 15, "mods": {"ctrl": false, "alt": false, "shift": false, "win": false}},
                    "accept_all": {"scan": 41, "mods": {"ctrl": false, "alt": false, "shift": false, "win": false}},
                    "dismiss": {"scan": 1, "mods": {"ctrl": false, "alt": false, "shift": false, "win": false}},
                    "force": {"scan": 41, "mods": {"ctrl": true, "alt": false, "shift": false, "win": false}},
                    "toggle_app": {"scan": 41, "mods": {"ctrl": true, "alt": true, "shift": false, "win": false}},
                    "toggle_global": null,
                    "plain_tab": null,
                    "rewrite": {"scan": 32, "mods": {"ctrl": true, "alt": false, "shift": false, "win": false}}
                },
                "enabled_by_default": true,
                "emoji": {"enabled":true,"preferred_skin_tone":"neutral","include_neutral_variant":false,"preferred_gender":"neutral"},
                "tab_enabled": true,
                "trailing_space": false,
                "complete_inside": false,
                "length": "medium",
                "esc_mode": "pause",
                "hide_from_capture": true,
                "double_space_period": true,
                "show_field_icon": true,
                "instructions": "",
                "rules": [],
                "record": false,
                "record_unaccepted": false,
                "personalize": "medium",
                "rewrite_profile": false,
                "autocorrect": {"show_fixes": true, "hold_back": true},
                "labs": {
                    "alternatives": {"enabled": false, "mode": "pause", "delay_ms": 2000, "key": null},
                    "synonyms": {"enabled": true, "mode": "pause", "delay_ms": 1500, "key": null},
                    "digits": true
                },
                "battery": {"on_demand_only": false, "lighter_model": false, "shorter": false}
            })
        );
        let of = Language::of_windows;
        assert_eq!([of("zh-CN"), of("zh-TW"), of("zh-Hans-CN"), of("ru-RU"), of("en-US"), of("de-DE"), of("")],
            [Language::Zh, Language::Zh, Language::Zh, Language::Ru, Language::En, Language::En, Language::En]);
        assert_eq!(Language::System.resolve(of("ru-RU")), Language::Ru);
        assert_eq!(Language::System.resolve(of("zh-CN")), Language::Zh);
        assert_eq!(Language::System.resolve(of("de-DE")), Language::En);
        assert_eq!(Language::En.resolve(Language::Ru), Language::En);
        assert_eq!(Language::Ru.resolve(Language::En), Language::Ru);
        assert_eq!(Language::Zh.resolve(Language::Ru), Language::Zh);
        assert_eq!([Language::Zh.code(), Language::Ru.code(), Language::En.code()], ["zh", "ru", "en"]);
    }

    /// Every suggestion setting away from its default.
    fn changed_suggest() -> suggest::Settings {
        use crate::keys::{Chord, Mods, SCAN_D};
        use crate::rules::{RuleKey, Rules};
        let rule = suggest::AppRule {
            excluded: false,
            tab_disabled: true,
            completions: None,
            tab: None,
            instructions: "Пиши по-деловому.".into(),
            language: Some("ru".into()),
            recording_disabled: true,
            improve_compatibility: true,
            editor_enabled: true,
            complete_in_code_editors: true,
            font: Some("SF Pro".into()),
        };
        let mut rules = Rules::default();
        rules.set(RuleKey::App("code".into()), rule);
        rules.set(RuleKey::Site("mail.google.com".into()), suggest::AppRule { excluded: true, ..Default::default() });
        let mut labs = crate::labs::Labs::default();
        labs.alternatives.enabled = true;
        labs.alternatives.mode = crate::labs::ShowMode::Shortcut;
        labs.alternatives.key = Some(Chord::new(SCAN_D, Mods { alt: true, ..Mods::default() }));
        labs.synonyms.delay_ms = 1_700;
        labs.digits = false;
        suggest::Settings {
            enabled_by_default: false,
            emoji: crate::emoji::Settings { enabled: false, ..Default::default() },
            bindings: crate::keys::Bindings {
                accept_word: None,
                toggle_global: Some(Chord::new(SCAN_D, Mods { ctrl: true, alt: false, shift: true, win: false })),
                plain_tab: Some(Chord::new(0xE04D, Mods { win: true, ..Mods::default() })),
                ..crate::keys::Bindings::default()
            },
            tab_enabled: false,
            trailing_space: true,
            complete_inside: true,
            length: crate::prompt::CompletionLength::Long,
            esc_mode: suggest::EscMode::OffInApp,
            instructions: "I write support replies.\nShort sentences.".into(),
            rules,
            record: true,
            record_unaccepted: true,
            personalize: crate::personal::profile::Strength::Strong,
            rewrite_profile: true,
            autocorrect: suggest::Autocorrect { show_fixes: false, hold_back: false },
            labs,
            battery: crate::power::BatterySettings { on_demand_only: true, lighter_model: true, shorter: true },
            hide_from_capture: false,
            double_space_period: false,
            show_field_icon: false,
        }
    }

    #[test]
    fn explicit_legacy_labs_delays_survive_load_and_save() {
        let d = dir("explicit-labs-delays");
        fs::create_dir_all(&d).unwrap();
        let path = d.join(SETTINGS_FILE);
        fs::write(&path, br#"{"suggest":{"labs":{"alternatives":{"delay_ms":800},"synonyms":{"delay_ms":600}}}}"#).unwrap();
        let loaded = Settings::load(&path, NOW);
        assert!(loaded.broken.is_none());
        assert_eq!(loaded.settings.suggest.labs.alternatives.delay_ms, 800);
        assert_eq!(loaded.settings.suggest.labs.synonyms.delay_ms, 600);
        loaded.settings.save(&path).unwrap();
        let reloaded = Settings::load(&path, NOW);
        assert!(reloaded.broken.is_none());
        assert_eq!(reloaded.settings, loaded.settings);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn spelling_dictionary_survives_the_file_and_preserves_valid_entries_during_recovery() {
        let d = dir("spelling");
        let path = d.join(SETTINGS_FILE);
        let mut settings = Settings::default();
        settings.spellcheck_words.set("Пайтон", true).unwrap();
        settings.save(&path).unwrap();
        let loaded = Settings::load(&path, NOW);
        assert!(loaded.broken.is_none());
        assert_eq!(loaded.settings.spellcheck_words, settings.spellcheck_words);
        let mut json = serde_json::to_value(&settings).unwrap();
        json["spellcheck_words"] = serde_json::json!(["Пайтон", "two words",
            {"word":"WritePilot","language":"any"}, {"word":"Rust","language":"unsupported"}]);
        fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
        let recovered = Settings::load(&path, NOW + 1);
        assert!(recovered.broken.is_some());
        assert!(recovered.settings.spellcheck_words.contains("пайтон"));
        assert!(recovered.settings.spellcheck_words.contains("WritePilot"));
        assert!(recovered.settings.spellcheck_words.contains_in("WritePilot", &crate::spelling::Language::from_tag("any").unwrap()));
        assert!(!recovered.settings.spellcheck_words.contains("Rust"));
        assert!(!recovered.settings.spellcheck_words.contains("two words"));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn suggest_settings_go_round_through_the_file() {
        let d = dir("round");
        let path = d.join(SETTINGS_FILE);
        let s = Settings { suggest: changed_suggest(), ..Settings::default() };
        s.save(&path).unwrap();
        let l = Settings::load(&path, NOW);
        assert!(l.broken.is_none());
        assert_eq!(l.settings, s);
        // Each of the three Esc modes and lengths survives.
        for (esc, length) in [
            (suggest::EscMode::Pause, crate::prompt::CompletionLength::Short),
            (suggest::EscMode::Ignore, crate::prompt::CompletionLength::Medium),
        ] {
            let s2 = Settings { suggest: suggest::Settings { esc_mode: esc, length, ..changed_suggest() }, ..Settings::default() };
            s2.save(&path).unwrap();
            assert_eq!(Settings::load(&path, NOW).settings, s2);
        }
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_file_of_the_previous_version_reads_with_default_suggestions() {
        let d = dir("old");
        fs::create_dir_all(&d).unwrap();
        let path = d.join(SETTINGS_FILE);
        // Written by the version before `suggest` existed.
        fs::write(&path, r#"{"language":"ru","model":{"Catalog":{"id":"gemma-4-e2b"}},"screen_context":true,"wizard_done":true}"#).unwrap();
        let l = Settings::load(&path, NOW);
        assert!(l.broken.is_none());
        assert_eq!(l.settings.suggest, suggest::Settings::default());
        assert!(l.settings.extra.is_empty());
        assert_eq!((l.settings.language, l.settings.screen_context, l.settings.wizard_done), (Language::Ru, true, true));
        // Part of `suggest`: the missing fields and keys take their defaults, an explicit null unassigns a key.
        fs::write(&path, r#"{"suggest":{"trailing_space":true,"bindings":{"rewrite":null},"rules":[["winword",{"tab_disabled":true}]]}}"#).unwrap();
        let s = Settings::load(&path, NOW).settings.suggest;
        assert!(s.trailing_space);
        assert_eq!(s.bindings.rewrite, None);
        assert_eq!(s.bindings.accept_word, crate::keys::Bindings::default().accept_word);
        assert_eq!(s.length, crate::prompt::CompletionLength::Medium);
        let rules: Vec<_> = s.rules.iter().map(|(k, r)| (k.clone(), r.clone())).collect();
        assert_eq!(rules, vec![(crate::rules::RuleKey::App("winword".into()), suggest::AppRule { tab_disabled: true, ..Default::default() })]);
        assert!(s.rule("WINWORD.EXE", None).tab_disabled);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_wrong_value_inside_suggest_resets_only_itself() {
        let d = dir("badsuggest");
        fs::create_dir_all(&d).unwrap();
        let path = d.join(SETTINGS_FILE);
        for (text, field) in [
            (r#"{"wizard_done":true,"suggest":{"trailing_space":true,"esc_mode":"sometimes"}}"#, "suggest.esc_mode"),
            (r#"{"wizard_done":true,"suggest":{"trailing_space":true,"length":"huge"}}"#, "suggest.length"),
            (r#"{"wizard_done":true,"suggest":{"trailing_space":true,"bindings":{"force":{"scan":"x"}}}}"#, "suggest.bindings.force"),
        ] {
            fs::write(&path, text).unwrap();
            let l = Settings::load(&path, NOW);
            let mut expected = Settings { wizard_done: true, ..Settings::default() };
            expected.suggest.trailing_space = true;
            assert_eq!(without_reports_choice(l.settings.clone()), expected, "{text}");
            let b = l.broken.expect(text);
            assert!(b.reason.ends_with(&format!("took the defaults: {field}")), "{text}: {}", b.reason);
            assert_eq!(fs::read_to_string(b.moved_to.unwrap()).unwrap(), text, "the file as it was is kept aside");
            // the repaired settings are in the file: the next start reads them without a complaint
            let again = Settings::load(&path, NOW);
            assert!(again.broken.is_none(), "{text}");
            assert_eq!(without_reports_choice(again.settings), expected, "{text}");
        }
        fs::remove_dir_all(&d).unwrap();
    }

    /// Everything away from its default, with one Labs field spoilt.
    #[test]
    fn one_spoilt_labs_field_keeps_every_other_setting() {
        let d = dir("badlabs");
        fs::create_dir_all(&d).unwrap();
        let path = d.join(SETTINGS_FILE);
        let mut cloud = CloudSettings::default();
        cloud.choose_cloud(crate::cloud::Provider::DeepSeek, "https://proxy.example.com/v1", "deepseek-chat", PathBuf::from(r"D:\keys\deepseek.txt"));
        let saved = Settings {
            spellcheck_words: crate::spelling::Words::try_from(vec!["WritePilot".into()]).unwrap(),
            language: Language::Ru,
            model: Some(ModelSource::Catalog { id: "qwen3-8b".into() }),
            screen_context: true,
            improve_positioning: Some(false),
            show_status_item: AutoUpdate(false),
            clipboard_context: true,
            wizard_done: true,
            suggest: changed_suggest(),
            cloud,
            recommended_seen: Some("gemma-4-e2b".into()),
            recommended_dismissed: Some("gemma-4-e4b".into()),
            download_asked: true,
            download_model: Some("qwen3-8b".into()),
            auto_update: AutoUpdate(false),
            remote_diagnostics: AutoUpdate(false),
            remote_diagnostics_unconfirmed: false,
            strip_at: Some(StripAt { x: 10, y: 20 }),
            extra: Map::new(),
        };
        let spoil = |change: &dyn Fn(&mut Value)| {
            let mut v = serde_json::to_value(&saved).unwrap();
            v["future_option"] = serde_json::json!({"a": [1, 2]});
            change(&mut v);
            fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
            Settings::load(&path, NOW)
        };
        let mut expected = saved.clone();
        expected.extra.insert("future_option".into(), serde_json::json!({"a": [1, 2]}));

        // `zh` reads back; a language this version does not know (as `zh` for a version before Chinese was added) is `system`
        assert_eq!(spoil(&|v| v["language"] = "zh".into()).settings.language, Language::Zh);
        let l = spoil(&|v| v["language"] = "xx".into());
        assert_eq!((l.settings.language, l.settings.screen_context), (Language::System, saved.screen_context));
        let mut zh = Settings::default();
        EditablePatch::parse(patch_map(serde_json::json!({"language":"zh"}))).unwrap().apply(&mut zh);
        assert_eq!((zh.language, serde_json::to_value(&zh).unwrap()["language"].clone()), (Language::Zh, Value::from("zh")));

        // an unknown value of an enum: this field alone takes its default, the feature's other fields stay
        let l = spoil(&|v| v["suggest"]["labs"]["alternatives"]["mode"] = "sometimes".into());
        let mut e = expected.clone();
        e.suggest.labs.alternatives.mode = crate::labs::Labs::default().alternatives.mode;
        assert_eq!(without_reports_choice(l.settings.clone()), without_reports_choice(e.clone()));
        assert!(e.suggest.labs.alternatives.enabled && e.suggest.labs.alternatives.key.is_some());
        assert!(l.broken.unwrap().reason.ends_with("took the defaults: suggest.labs.alternatives.mode"));

        // a wrong type
        let l = spoil(&|v| v["suggest"]["labs"]["synonyms"]["delay_ms"] = "soon".into());
        let mut e = expected.clone();
        e.suggest.labs.synonyms.delay_ms = 1_500;
        assert_eq!(without_reports_choice(l.settings.clone()), without_reports_choice(e.clone()));
        assert!(l.broken.unwrap().reason.ends_with("took the defaults: suggest.labs.synonyms.delay_ms"));

        // a field missing from a Labs feature is not damage: it takes this feature's own default
        let l = spoil(&|v| {
            v["suggest"]["labs"]["synonyms"].as_object_mut().unwrap().remove("enabled");
            v["suggest"]["labs"]["alternatives"].as_object_mut().unwrap().remove("delay_ms");
        });
        let mut e = expected.clone();
        e.suggest.labs.synonyms.enabled = true;
        e.suggest.labs.alternatives.delay_ms = 2_000;
        assert_eq!(l.settings, e);
        assert!(l.broken.is_none(), "{:?}", l.broken);
        assert!(path.exists(), "nothing was moved");

        // a whole feature of the wrong shape takes its default, the other one stays
        let l = spoil(&|v| v["suggest"]["labs"]["alternatives"] = Value::Bool(true));
        let mut e = expected.clone();
        e.suggest.labs.alternatives = crate::labs::Labs::default().alternatives;
        assert_eq!(without_reports_choice(l.settings.clone()), without_reports_choice(e.clone()));
        assert_eq!(e.suggest.labs.synonyms.delay_ms, 1_700);

        // one spoilt rule of the list goes, the other rules stay
        let l = spoil(&|v| v["suggest"]["rules"][0]["rule"]["tab_disabled"] = "no".into());
        let mut e = expected.clone();
        let spoilt = saved.suggest.rules.iter().next().unwrap().0.clone();
        e.suggest.rules.remove(&spoilt);
        assert_eq!(without_reports_choice(l.settings.clone()), without_reports_choice(e.clone()));
        assert_eq!(l.settings.suggest.rules.iter().count(), 1);
        assert!(l.broken.unwrap().reason.ends_with("took the defaults: suggest.rules[0]"));

        // two spoilt fields in different places
        let l = spoil(&|v| {
            v["language"] = "de".into();
            v["cloud"]["enabled"] = "yes".into();
        });
        let reason = l.broken.unwrap().reason;
        assert!(reason.contains("language") && reason.contains("cloud.enabled"), "{reason}");
        assert_eq!(l.settings.suggest, expected.suggest);
        assert_eq!(l.settings.language, Language::System);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn missing_directory_gives_defaults_and_save_creates_it() {
        let d = dir("missing");
        let path = d.join("deeper").join(SETTINGS_FILE);
        let l = Settings::load(&path, NOW);
        assert!(l.broken.is_none());
        assert_eq!(l.settings, Settings::default());
        let mut cloud = CloudSettings::default();
        cloud.choose_cloud(crate::cloud::Provider::DeepSeek, "https://proxy.example.com/v1", "deepseek-chat", PathBuf::from(r"D:\keys\deepseek.txt"));
        let s = Settings {
            language: Language::Ru,
            spellcheck_words: crate::spelling::Words::try_from(vec!["WritePilot".into()]).unwrap(),
            model: Some(ModelSource::Catalog { id: "qwen3-8b".into() }),
            screen_context: true,
            improve_positioning: Some(false),
            show_status_item: AutoUpdate(false),
            clipboard_context: true,
            wizard_done: true,
            suggest: changed_suggest(),
            cloud,
            recommended_seen: Some("gemma-4-e2b".into()),
            recommended_dismissed: Some("gemma-4-e4b".into()),
            download_asked: true,
            download_model: Some("qwen3-8b".into()),
            auto_update: AutoUpdate(false),
            remote_diagnostics: AutoUpdate(false),
            remote_diagnostics_unconfirmed: false,
            strip_at: None,
            extra: Map::new(),
        };
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path, NOW).settings, s);
        assert!(Settings::load(&path, NOW).settings.cloud.cloud_chosen());
        // No temporary file is left behind.
        assert_eq!(files(&d.join("deeper")), [SETTINGS_FILE]);
        let s2 = Settings { model: Some(ModelSource::UserFile { path: PathBuf::from(r"D:\models\own.gguf") }), ..s };
        s2.save(&path).unwrap();
        assert_eq!(Settings::load(&path, NOW).settings, s2);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn unknown_fields_survive_a_rewrite() {
        let d = dir("extra");
        fs::create_dir_all(&d).unwrap();
        let path = d.join(SETTINGS_FILE);
        fs::write(&path, r#"{"language":"en","future_option":{"a":[1,2]},"battery_light_model":true}"#).unwrap();
        let mut s = Settings::load(&path, NOW).settings;
        assert_eq!(s.language, Language::En);
        assert_eq!(s.model, None);
        assert_eq!(s.extra.len(), 2);
        s.wizard_done = true;
        s.suggest.complete_inside = true;
        s.save(&path).unwrap();
        let v: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(v["suggest"]["complete_inside"], Value::Bool(true));
        assert_eq!(Settings::load(&path, NOW).settings, s);
        assert_eq!(v["future_option"], serde_json::json!({"a": [1, 2]}));
        assert_eq!(v["battery_light_model"], Value::Bool(true));
        assert_eq!(v["wizard_done"], Value::Bool(true));
        assert_eq!(v["language"], "en");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn an_unreadable_file_is_kept_aside_and_the_defaults_take_its_place() {
        let d = dir("unreadable");
        fs::create_dir_all(&d).unwrap();
        let path = d.join(SETTINGS_FILE);
        fs::write(&path, "not json at all").unwrap();
        let l = Settings::load(&path, NOW);
        assert_eq!(without_reports_choice(l.settings.clone()), Settings::default());
        assert_eq!(l.broken.as_ref().unwrap().moved_to.as_deref(), Some(d.join(format!("{SETTINGS_FILE}.broken-{NOW}")).as_path()));
        assert_eq!(files(&d), vec![SETTINGS_FILE.to_string(), format!("{SETTINGS_FILE}.broken-{NOW}")]);
        assert_eq!(fs::read_to_string(d.join(format!("{SETTINGS_FILE}.broken-{NOW}"))).unwrap(), "not json at all");
        assert_eq!(without_reports_choice(serde_json::from_str::<Settings>(&fs::read_to_string(&path).unwrap()).unwrap()), Settings::default());
        fs::remove_dir_all(&d).unwrap();
    }

    /// A damaged file that could not be moved aside is never overwritten: it is the only copy of what the user had.
    #[test]
    fn settings_go_in_place_of_a_damaged_file_only_once_it_is_kept_aside() {
        let d = dir("inplace");
        fs::create_dir_all(&d).unwrap();
        let path = d.join(SETTINGS_FILE);
        fs::write(&path, "damaged").unwrap();
        write_in_place(&Settings::default(), &path, None);
        assert_eq!(fs::read_to_string(&path).unwrap(), "damaged");
        let aside = d.join(format!("{SETTINGS_FILE}.broken-{NOW}"));
        fs::rename(&path, &aside).unwrap();
        write_in_place(&Settings::default(), &path, Some(&aside));
        assert_eq!(serde_json::from_str::<Settings>(&fs::read_to_string(&path).unwrap()).unwrap(), Settings::default());
        assert_eq!(fs::read_to_string(&aside).unwrap(), "damaged");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn damaged_files_give_defaults_and_are_moved_aside() {
        let d = dir("broken");
        fs::create_dir_all(&d).unwrap();
        let path = d.join(SETTINGS_FILE);
        let cases: [(&str, &str); 5] = [
            ("", "empty"),
            ("  \n", "empty"),
            (r#"{"language":"ru","wizard_do"#, "not valid"),
            (r#"{"language":"de"}"#, "not valid"),
            ("[1,2]", "not valid"),
        ];
        for (i, (text, why)) in cases.iter().enumerate() {
            fs::write(&path, text).unwrap();
            let l = Settings::load(&path, NOW);
            assert_eq!(without_reports_choice(l.settings.clone()), Settings::default(), "{text:?}");
            let b = l.broken.expect(text);
            assert!(b.reason.contains(why), "{text:?}: {}", b.reason);
            let moved = b.moved_to.unwrap();
            let expected = if i == 0 { format!("{SETTINGS_FILE}.broken-{NOW}") } else { format!("{SETTINGS_FILE}.broken-{NOW}-{i}") };
            assert_eq!(moved.file_name().unwrap().to_string_lossy(), expected);
            assert_eq!(fs::read_to_string(&moved).unwrap(), *text, "the damaged content is kept");
            // the defaults are written in place of every damaged file: the next start reads them
            // without a complaint and without moving anything aside again
            let again = Settings::load(&path, NOW);
            assert!(again.broken.is_none(), "{text:?}: {:?}", again.broken);
            assert_eq!(without_reports_choice(again.settings), Settings::default(), "{text:?}");
        }
        // After a damaged file the next save works and the file loads again.
        Settings { wizard_done: true, ..Settings::default() }.save(&path).unwrap();
        assert!(Settings::load(&path, NOW).settings.wizard_done);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn wrong_type_of_a_known_field_is_damage() {
        let d = dir("types");
        fs::create_dir_all(&d).unwrap();
        let path = d.join(SETTINGS_FILE);
        fs::write(&path, r#"{"screen_context":"yes"}"#).unwrap();
        let l = Settings::load(&path, NOW);
        assert!(!l.settings.screen_context);
        assert!(l.broken.is_some());
        // ... and costs nothing else
        fs::write(&path, r#"{"screen_context":"yes","wizard_done":true,"language":"ru"}"#).unwrap();
        let l = Settings::load(&path, NOW);
        assert_eq!((l.settings.screen_context, l.settings.wizard_done, l.settings.language), (false, true, Language::Ru));
        assert!(l.broken.unwrap().reason.ends_with("took the defaults: screen_context"));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_first_start_gets_the_example_instructions_of_the_system_language() {
        let dir = std::env::temp_dir().join(format!("wp-settings-locale-{}", std::process::id()));
        let path = dir.join("settings.json");
        let _ = fs::remove_dir_all(&dir);
        let first = Settings::load_for_locale(&path, 1, "ru-RU").settings;
        assert_eq!(first.suggest.instructions, crate::personal::instructions::default_for_locale("ru-RU"));
        assert!(first.suggest.instructions.starts_with("Я пишу"));
        assert_eq!(Settings::load_for_locale(&path, 1, "en-US").settings.suggest.instructions, crate::personal::instructions::default_for_locale("en-US"));
        // a saved file keeps what the user left, even an emptied field
        let mut saved = first.clone();
        saved.suggest.instructions.clear();
        saved.save(&path).unwrap();
        assert_eq!(Settings::load_for_locale(&path, 1, "ru-RU").settings.suggest.instructions, "");
        let _ = fs::remove_dir_all(&dir);
    }

    // The reports choice is never guessed from a file that could not be read or was damaged.

    use crate::telemetry::{Recorder, Report, Reports};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    const VERSION: &str = "0.1.0-20261115-abcdef0";

    /// The journal of an earlier session in `<d>/reports` and its bytes.
    fn old_journal(d: &Path) -> (PathBuf, Vec<u8>) {
        let reports = d.join("reports");
        fs::create_dir_all(&reports).unwrap();
        Report::new(VERSION).save(&reports.join("current.json")).unwrap();
        let bytes = fs::read(reports.join("current.json")).unwrap();
        (reports, bytes)
    }

    /// A sender over `reports` in `mode` whose transport only counts its calls.
    fn sender(reports: &Path, mode: Reports) -> (Recorder, Arc<Mutex<usize>>) {
        let calls = Arc::new(Mutex::new(0));
        let count = calls.clone();
        let r = Recorder::start_with(reports.to_path_buf(), VERSION, mode, move |_| { *count.lock().unwrap() += 1; true }, Duration::ZERO, Duration::from_secs(300));
        (r, calls)
    }

    fn calls_after(calls: &Arc<Mutex<usize>>, wait: Duration) -> usize {
        std::thread::sleep(wait);
        *calls.lock().unwrap()
    }

    fn switch(on: bool) -> EditablePatch {
        EditablePatch::parse(patch_map(serde_json::json!({ "remote_diagnostics": on }))).unwrap()
    }

    #[test]
    fn a_first_run_sends_reports_and_a_saved_refusal_discards_the_queue() {
        let d = dir("first-run");
        let path = d.join(SETTINGS_FILE);
        let l = Settings::load(&path, NOW);
        assert_eq!(l.found, Found::FirstRun);
        assert_eq!(l.settings.reports(), Reports::On, "on at the first start");
        let file = SettingsFile::new(path.clone());
        let mut s = l.settings;
        switch(false).apply(&mut s);
        file.save(&s).unwrap();
        let l = Settings::load(&path, NOW);
        assert_eq!((l.found, l.settings.reports()), (Found::Read, Reports::Off));
        let (reports, _) = old_journal(&d);
        let (r, calls) = sender(&reports, l.settings.reports());
        let until = std::time::Instant::now() + Duration::from_secs(4);
        while reports.join("current.json").exists() {
            assert!(std::time::Instant::now() < until, "a refusal discards the journal");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(calls_after(&calls, Duration::from_millis(300)), 0);
        drop(r);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_file_held_for_a_moment_is_read_on_a_later_try() {
        let mut tries = 0;
        let read = read_patiently(|| { tries += 1; if tries < 3 { Err(io::Error::from(io::ErrorKind::PermissionDenied)) } else { Ok(b"{}".to_vec()) } }, 5, Duration::ZERO);
        assert_eq!(read.unwrap(), b"{}");
        assert_eq!(tries, 3);
        let mut tries = 0;
        let read = read_patiently(|| { tries += 1; Err(io::Error::from(io::ErrorKind::PermissionDenied)) }, 5, Duration::ZERO);
        assert_eq!((read.unwrap_err().kind(), tries), (io::ErrorKind::PermissionDenied, 5));
        let mut tries = 0;
        let read = read_patiently(|| { tries += 1; Err(io::Error::from(io::ErrorKind::NotFound)) }, 5, Duration::ZERO);
        assert_eq!((read.unwrap_err().kind(), tries), (io::ErrorKind::NotFound, 1), "a missing file is not retried");
    }

    // A file that cannot be read is handled as a damaged one.

    #[test]
    fn an_unreadable_file_is_kept_aside_and_replaced_with_the_defaults_and_saves_work() {
        let d = dir("unreadable-kept");
        let path = d.join(SETTINGS_FILE);
        // a directory in place of the file: reading it is an I/O error that is not «not found», and it cannot be copied
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("inside"), "the user's").unwrap();
        let (reports, journal) = old_journal(&d);
        let l = Settings::load(&path, NOW);
        assert_eq!(l.found, Found::Damaged);
        let broken = l.broken.as_ref().unwrap();
        assert!(broken.reason.starts_with("cannot read"), "{}", broken.reason);
        let kept = broken.moved_to.clone().expect("the original is kept aside");
        assert_eq!(kept, d.join(format!("{SETTINGS_FILE}.broken-{NOW}")));
        assert_eq!(fs::read_to_string(kept.join("inside")).unwrap(), "the user's");
        assert_eq!(files(&d), ["reports".to_string(), SETTINGS_FILE.into(), format!("{SETTINGS_FILE}.broken-{NOW}")]);

        // the replacement: defaults that read, the reports choice unconfirmed, «Update automatically» off
        let written: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(written["remote_diagnostics"], Value::Bool(false));
        assert_eq!(written["remote_diagnostics_unconfirmed"], Value::Bool(true));
        assert_eq!(written["auto_update"], Value::Bool(false));
        let next = Settings::load(&path, NOW + 1);
        assert_eq!(next.found, Found::Read);
        assert_eq!(without_reports_choice(next.settings.clone()), without_reports_choice(Settings::default()));
        assert_eq!((next.settings.reports(), next.settings.auto_update), (Reports::Paused, AutoUpdate(false)));
        assert_eq!((l.settings.reports(), l.settings.auto_update), (Reports::Paused, AutoUpdate(false)), "this run");
        assert!(!l.settings.wizard_done, "the wizard opens, as after any damaged file");

        // no report goes out before the user's explicit choice; the queue stays as it was
        let (r, calls) = sender(&reports, l.settings.reports());
        r.record(&serde_json::json!({"event":"runtime","engine":"ready"}));
        assert_eq!(calls_after(&calls, Duration::from_millis(900)), 0);
        assert_eq!(fs::read(reports.join("current.json")).unwrap(), journal);

        // saves work as after any repair; another setting does not confirm the choice, the explicit «off» does
        let mut s = l.settings.clone();
        EditablePatch::parse(patch_map(serde_json::json!({"language": "ru"}))).unwrap().apply(&mut s);
        l.file.save(&s).unwrap();
        let back = Settings::load(&path, NOW + 2);
        assert_eq!((back.found, back.settings.language, back.settings.reports()), (Found::Read, Language::Ru, Reports::Paused));
        switch(false).apply(&mut s);
        l.file.save(&s).unwrap();
        assert_eq!(Settings::load(&path, NOW + 3).settings.reports(), Reports::Off);
        assert_eq!(files(&d), ["reports".to_string(), SETTINGS_FILE.into(), format!("{SETTINGS_FILE}.broken-{NOW}")], "no further copies");
        assert_eq!(calls_after(&calls, Duration::ZERO), 0);
        drop(r);
        fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_can_be_neither_read_kept_nor_replaced_is_kept_aside_by_the_first_save_that_writes() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path, m: u32| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        let d = dir("unkept");
        let folder = d.join("data");
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join(SETTINGS_FILE);
        let original = r#"{"remote_diagnostics":false,"language":"de"}"#;
        fs::write(&path, original).unwrap();
        mode(&path, 0o000); // cannot be read or copied
        mode(&folder, 0o555); // nothing can be linked, moved or written next to it
        let l = Settings::load_with(&path, NOW, 2, Duration::ZERO);
        assert_eq!(l.found, Found::Damaged, "the test needs a user that file modes stop (not root)");
        assert!(l.broken.as_ref().unwrap().reason.starts_with("cannot read"));
        assert_eq!(l.broken.as_ref().unwrap().moved_to, None);
        assert_eq!(files(&folder), [SETTINGS_FILE], "nothing was written");
        // the defaults of a replacement, in memory: reports paused, nothing updates by itself
        assert_eq!((l.settings.reports(), l.settings.auto_update), (Reports::Paused, AutoUpdate(false)));
        let (reports, _) = old_journal(&d);
        let (r, calls) = sender(&reports, l.settings.reports());
        assert_eq!(calls_after(&calls, Duration::from_millis(600)), 0);

        // a save that cannot write either keeps trying later
        let mut s = l.settings.clone();
        EditablePatch::parse(patch_map(serde_json::json!({"language": "ru"}))).unwrap().apply(&mut s);
        assert!(l.file.save(&s).is_err());
        assert_eq!(files(&folder), [SETTINGS_FILE]);

        // once the folder can be written, the first save keeps the original aside before it writes
        mode(&folder, 0o755);
        l.file.save(&s).unwrap();
        let kept = folder.join(format!("{SETTINGS_FILE}.broken-{NOW}"));
        assert_eq!(files(&folder), [SETTINGS_FILE.to_string(), format!("{SETTINGS_FILE}.broken-{NOW}")]);
        mode(&kept, 0o600);
        assert_eq!(fs::read_to_string(&kept).unwrap(), original);
        let back = Settings::load(&path, NOW + 1);
        assert_eq!((back.found, back.settings.language, back.settings.reports()), (Found::Read, Language::Ru, Reports::Paused));
        // kept once: a later save writes only the settings
        l.file.save(&s).unwrap();
        assert_eq!(files(&folder).len(), 2);
        assert_eq!(calls_after(&calls, Duration::ZERO), 0);
        drop(r);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_damaged_file_pauses_reports_until_the_switch_is_saved_and_never_goes_missing() {
        let d = dir("damaged");
        fs::create_dir_all(&d).unwrap();
        let path = d.join(SETTINGS_FILE);
        fs::write(&path, r#"{"remote_diagnostics":false,"wizard_do"#).unwrap();
        // the settings file must exist at every moment of the repair
        let watching = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let missing = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let watcher = {
            let (watching, missing, path) = (watching.clone(), missing.clone(), path.clone());
            std::thread::spawn(move || {
                while watching.load(std::sync::atomic::Ordering::SeqCst) {
                    if fs::symlink_metadata(&path).is_err() { missing.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }
                }
            })
        };
        let l = Settings::load(&path, NOW);
        watching.store(false, std::sync::atomic::Ordering::SeqCst);
        watcher.join().unwrap();
        assert_eq!(missing.load(std::sync::atomic::Ordering::SeqCst), 0, "the settings file went missing during the repair");
        assert_eq!(l.found, Found::Damaged);
        assert_eq!(l.settings.reports(), Reports::Paused);
        let kept = l.broken.as_ref().unwrap().moved_to.clone().unwrap();
        assert_eq!(fs::read_to_string(&kept).unwrap(), r#"{"remote_diagnostics":false,"wizard_do"#);
        let written: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(written["remote_diagnostics_unconfirmed"], Value::Bool(true), "the marker is in the replacement");

        // a later start still waits: the marker is in the file
        let l = Settings::load(&path, NOW);
        assert_eq!((l.found, l.settings.reports()), (Found::Read, Reports::Paused));
        let (reports, journal) = old_journal(&d);
        let (r, calls) = sender(&reports, l.settings.reports());
        assert_eq!(calls_after(&calls, Duration::from_millis(600)), 0);
        assert_eq!(fs::read(reports.join("current.json")).unwrap(), journal);

        // another setting saved does not confirm the choice
        let file = SettingsFile::new(path.clone());
        let mut s = l.settings;
        EditablePatch::parse(patch_map(serde_json::json!({"language": "ru"}))).unwrap().apply(&mut s);
        file.save(&s).unwrap();
        assert!(path.exists());
        assert_eq!(Settings::load(&path, NOW).settings.reports(), Reports::Paused);
        assert_eq!(calls_after(&calls, Duration::from_millis(300)), 0);

        // the user switches reports on: they go, and the marker is gone from the file
        switch(true).apply(&mut s);
        file.save(&s).unwrap();
        assert!(path.exists());
        r.set_mode(s.reports());
        let until = std::time::Instant::now() + Duration::from_secs(4);
        while *calls.lock().unwrap() == 0 {
            assert!(std::time::Instant::now() < until, "reports do not go after the explicit «on»");
            std::thread::sleep(Duration::from_millis(20));
        }
        let l = Settings::load(&path, NOW);
        assert_eq!((l.settings.reports(), l.settings.language), (Reports::On, Language::Ru));
        assert!(serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap().get("remote_diagnostics_unconfirmed").is_none());
        drop(r);

        // an explicit «off» after damage is a refusal like any other
        fs::write(&path, "[1,2]").unwrap();
        let mut s = Settings::load(&path, NOW + 1).settings;
        assert_eq!(s.reports(), Reports::Paused);
        switch(false).apply(&mut s);
        assert_eq!(s.reports(), Reports::Off);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_readable_switch_of_a_damaged_file_is_not_taken_from_it() {
        let d = dir("salvage");
        fs::create_dir_all(&d).unwrap();
        let path = d.join(SETTINGS_FILE);
        for (i, switch) in ["false", "true"].iter().enumerate() {
            fs::write(&path, format!(r#"{{"remote_diagnostics":{switch},"language":"de","wizard_done":true}}"#)).unwrap();
            let l = Settings::load(&path, NOW + i as u64);
            assert_eq!(l.found, Found::Damaged);
            assert!(l.settings.wizard_done, "the rest of the file is kept");
            assert_eq!(l.settings.reports(), Reports::Paused, "remote_diagnostics: {switch}");
        }
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_missing_file_next_to_a_kept_damaged_copy_is_not_a_first_run() {
        let d = dir("trace");
        fs::create_dir_all(&d).unwrap();
        let path = d.join(SETTINGS_FILE);
        fs::write(d.join(format!("{SETTINGS_FILE}.broken-{NOW}")), r#"{"remote_diagnostics":false"#).unwrap();
        let l = Settings::load_for_locale(&path, NOW + 1, "ru-RU");
        assert_ne!(l.found, Found::FirstRun);
        assert_eq!(l.settings.reports(), Reports::Paused);
        assert_eq!(l.settings.suggest.instructions, Settings::default().suggest.instructions, "no first-run example");
        assert!(path.exists(), "the replacement is written");
        assert_eq!(Settings::load(&path, NOW + 2).settings.reports(), Reports::Paused);
        fs::remove_dir_all(&d).unwrap();
    }

    /// The switch as a build that does not know the marker reads it: only `remote_diagnostics`.
    fn older_build_reads_reports(path: &Path) -> bool {
        let v: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        v.get("remote_diagnostics").and_then(Value::as_bool).unwrap_or(true)
    }

    #[test]
    fn the_replacement_of_a_damaged_file_writes_the_reports_switch_off_with_the_marker() {
        let d = dir("replacement-off");
        fs::create_dir_all(&d).unwrap();
        let path = d.join(SETTINGS_FILE);
        // not an object, an object with a field that does not read, and a missing file next to a kept damaged copy
        let cases: [Option<&str>; 3] = [Some("[1,2]"), Some(r#"{"remote_diagnostics":true,"language":"de"}"#), None];
        for (i, text) in cases.iter().enumerate() {
            match text {
                Some(text) => fs::write(&path, text).unwrap(),
                None => fs::remove_file(&path).unwrap(),
            }
            let l = Settings::load(&path, NOW + i as u64);
            assert_eq!(l.found, Found::Damaged, "{text:?}");
            let written: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(written["remote_diagnostics"], Value::Bool(false), "{text:?}: the switch is written off");
            assert_eq!(written["remote_diagnostics_unconfirmed"], Value::Bool(true), "{text:?}: with the marker");
            assert!(!older_build_reads_reports(&path), "{text:?}: a build without the marker reads «off»");
            // this build reads the marker as a pause, and the explicit «on» switches reports on
            let mut s = Settings::load(&path, NOW).settings;
            assert_eq!(s.reports(), Reports::Paused, "{text:?}");
            switch(true).apply(&mut s);
            assert_eq!(s.reports(), Reports::On, "{text:?}");
        }
        fs::remove_dir_all(&d).unwrap();
    }

    // Nothing updates by itself on a choice the user did not make.

    #[test]
    fn a_damaged_file_keeps_update_automatically_only_when_its_field_read() {
        let d = dir("damaged-update");
        fs::create_dir_all(&d).unwrap();
        let path = d.join(SETTINGS_FILE);
        let cases: [(&str, bool); 5] = [
            (r#"{"auto_update":true,"language":"de"}"#, true),
            (r#"{"auto_update":false,"language":"de"}"#, false),
            (r#"{"auto_update":"yes","wizard_done":true}"#, false),
            (r#"{"language":"de","wizard_done":true}"#, false),
            ("[1,2]", false),
        ];
        for (i, (text, kept)) in cases.iter().enumerate() {
            fs::write(&path, text).unwrap();
            let l = Settings::load(&path, NOW + i as u64);
            assert_eq!(l.found, Found::Damaged, "{text}");
            assert_eq!(l.settings.auto_update, AutoUpdate(*kept), "{text}: this run");
            let written: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(written["auto_update"], Value::Bool(*kept), "{text}: the replacement");
            assert_eq!(Settings::load(&path, NOW).settings.auto_update, AutoUpdate(*kept), "{text}: the next start");
        }
        // a missing file next to a kept damaged copy: the choice is not known either
        fs::remove_file(&path).unwrap();
        let l = Settings::load(&path, NOW + 10);
        assert_eq!((l.found, l.settings.auto_update), (Found::Damaged, AutoUpdate(false)));
        // the user switches it on: an ordinary save, read back on
        let mut s = l.settings;
        EditablePatch::parse(patch_map(serde_json::json!({"auto_update": true}))).unwrap().apply(&mut s);
        SettingsFile::new(path.clone()).save(&s).unwrap();
        assert_eq!(Settings::load(&path, NOW).settings.auto_update, AutoUpdate(true));
        fs::remove_dir_all(&d).unwrap();
    }

    /// The three ways of keeping an unreadable original aside, each with its rule. A copy and a
    /// hard link leave the settings file in place until its replacement is written over it (the write finds the
    /// original there); a move is the last resort and happens without that write.
    #[test]
    fn an_unreadable_original_is_kept_by_a_copy_else_a_link_else_a_move() {
        let d = dir("keep-three-ways");
        fs::create_dir_all(&d).unwrap();
        let path = d.join(SETTINGS_FILE);
        let settings = unconfirmed(Settings::default(), false);
        let fails: KeepAside = &|_, _| Err(io::Error::other("cannot"));
        let aside = d.join(format!("{SETTINGS_FILE}.broken-{NOW}"));
        let replaced = |p: &Path| serde_json::from_slice::<Value>(&fs::read(p).unwrap()).unwrap()["remote_diagnostics_unconfirmed"] == Value::Bool(true);
        for way in ["copy", "link", "move"] {
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            fs::write(&path, "the original").unwrap();
            let linked = std::cell::Cell::new(false);
            let link_once: KeepAside = &|p, now| { linked.set(true); link_aside(p, now) };
            let keep: [KeepAside; 2] = match way {
                "copy" => [&copy_aside, fails],
                "link" => [fails, link_once],
                _ => [fails, fails],
            };
            let mut seen = None;
            let (kept, written) = keep_aside_and_write_by(&settings, &path, NOW, keep, &mut |p| {
                seen = Some(fs::read_to_string(p).ok());
                settings.save(p)
            });
            written.unwrap();
            assert_eq!(kept.as_deref(), Some(aside.as_path()), "{way}");
            assert_eq!(fs::read_to_string(&aside).unwrap(), "the original", "{way}: the original is kept aside");
            assert!(replaced(&path), "{way}: the defaults are written in its place");
            match way {
                // the copy did it: the link is not even tried
                "copy" => assert!(!linked.get()),
                "link" => assert!(linked.get()),
                _ => {}
            }
            if way == "move" {
                assert_eq!(seen, None, "{way}: the replacement is renamed in, not written over the original");
            } else {
                assert_eq!(seen, Some(Some("the original".into())), "{way}: the settings file is there all the time");
            }
            assert_eq!(files(&d), [SETTINGS_FILE.to_string(), format!("{SETTINGS_FILE}.broken-{NOW}")], "{way}");
        }
        fs::remove_dir_all(&d).unwrap();
    }

    /// The file is kept aside but its replacement cannot be written (the file is busy): the next
    /// start does not keep the same original a second time, by a link or by a copy. Another original is kept anew.
    /// After the defaults replaced the whole file the wizard opens only without a model on disk; what
    /// memory holds is what the file holds, so the next start sees the same. A first run and a file read as usual are
    /// as before.
    #[test]
    fn after_a_replacement_the_wizard_opens_only_without_a_model_on_disk() {
        let d = dir("wizard-after-repair");
        let path = d.join(SETTINGS_FILE);
        let wizard_on_disk = |path: &Path| serde_json::from_str::<Settings>(&fs::read_to_string(path).unwrap()).unwrap().wizard_done;
        for model in [true, false] {
            // a file that is not settings at all
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            fs::write(&path, "not json at all").unwrap();
            let mut l = Settings::load(&path, NOW);
            assert_eq!((l.found, l.replaced), (Found::Damaged, Some(true)));
            assert_eq!(l.wizard_needed(model), !model, "garbage, model on disk {model}");
            assert_eq!((l.settings.wizard_done, wizard_on_disk(&path)), (model, model), "memory and file agree");
            assert!(l.settings.remote_diagnostics_unconfirmed, "the choice about reports still waits");
            let mut next = Settings::load(&path, NOW + 1);
            assert_eq!((next.found, next.wizard_needed(model)), (Found::Read, !model), "the next start sees the same");
            // an unreadable file (a directory in its place): moved aside and replaced
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(path.join("inside")).unwrap();
            let mut l = Settings::load(&path, NOW);
            assert_eq!(l.replaced, Some(true));
            assert_eq!(l.wizard_needed(model), !model, "unreadable, model on disk {model}");
            assert_eq!(wizard_on_disk(&path), model);
        }
        // a first run stays a first run, with a model on disk too
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let mut l = Settings::load(&path, NOW);
        assert_eq!((l.found, l.replaced), (Found::FirstRun, None));
        assert!(l.wizard_needed(true));
        assert!(!path.exists(), "nothing written at a first run");
        // a file read as usual keeps its own mark
        Settings::default().save(&path).unwrap();
        let mut l = Settings::load(&path, NOW);
        assert!(l.wizard_needed(true));
        assert!(!wizard_on_disk(&path));
        Settings { wizard_done: true, ..Settings::default() }.save(&path).unwrap();
        assert!(!Settings::load(&path, NOW).wizard_needed(false));
        fs::remove_dir_all(&d).unwrap();
    }

    /// A save whose rename fails (on Windows: the settings file kept busy by another program) leaves no temporary file
    /// next to the settings, and one left by an earlier run is gone after the next start.
    #[test]
    fn no_temporary_file_stays_after_a_failed_save_or_from_an_earlier_run() {
        let d = dir("no-tmp");
        let path = d.join(SETTINGS_FILE);
        // a directory with something in it in place of the file: the temporary file is written, the rename over it fails
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("inside"), "x").unwrap();
        assert!(Settings::default().save(&path).is_err());
        assert_eq!(files(&d), [SETTINGS_FILE.to_string()], "the failed save left its temporary file");
        assert!(SettingsFile::new(path.clone()).save(&Settings::default()).is_err());
        assert_eq!(files(&d), [SETTINGS_FILE.to_string()]);
        fs::remove_dir_all(&path).unwrap();
        // an earlier run stopped between writing and renaming: its temporary file goes at the next start, read or not
        for first_run in [false, true] {
            if !first_run { Settings::default().save(&path).unwrap(); } else { let _ = fs::remove_file(&path); }
            fs::write(d.join(format!("{SETTINGS_FILE}.tmp")), "{\"language\": \"ru\"").unwrap();
            let l = Settings::load(&path, NOW);
            assert_eq!(l.found, if first_run { Found::FirstRun } else { Found::Read });
            assert!(!d.join(format!("{SETTINGS_FILE}.tmp")).exists(), "first run {first_run}");
        }
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn an_original_kept_aside_is_not_kept_again_while_its_replacement_fails() {
        let d = dir("keep-once");
        let path = d.join(SETTINGS_FILE);
        let settings = unconfirmed(Settings::default(), false);
        let fails: KeepAside = &|_, _| Err(io::Error::other("cannot"));
        let busy = &mut |_: &Path| Err(io::Error::other("the file is busy"));
        for (way, keep) in [("copy", [&copy_aside as KeepAside, fails]), ("link", [fails, &link_aside as KeepAside])] {
            let _ = fs::remove_dir_all(&d);
            fs::create_dir_all(&d).unwrap();
            fs::write(&path, "the original").unwrap();
            let first = keep_aside_and_write_by(&settings, &path, NOW, keep, busy);
            assert!(first.1.is_err());
            let first = first.0.expect(way);
            for start in 1..=3 {
                let (kept, written) = keep_aside_and_write_by(&settings, &path, NOW + start, keep, busy);
                assert!(written.is_err());
                assert_eq!(kept.as_deref(), Some(first.as_path()), "{way}: start {start} names the copy already kept");
            }
            assert_eq!(files(&d), [SETTINGS_FILE.to_string(), format!("{SETTINGS_FILE}.broken-{NOW}")], "{way}: one copy");
            // another original (a new file in its place, not a write through the link) is kept anew
            fs::remove_file(&path).unwrap();
            fs::write(&path, "another original").unwrap();
            let (kept, _) = keep_aside_and_write_by(&settings, &path, NOW + 9, keep, busy);
            assert_eq!(kept, Some(d.join(format!("{SETTINGS_FILE}.broken-{}", NOW + 9))), "{way}");
            assert_eq!(fs::read_to_string(d.join(format!("{SETTINGS_FILE}.broken-{NOW}"))).unwrap(), "the original", "{way}");
        }
        fs::remove_dir_all(&d).unwrap();
    }
}
