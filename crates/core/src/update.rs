//! Update of the portable version: everything about it that does not need Windows.
//!
//! - [`verify_manifest`]: `latest.json` counts only with a valid minisign signature (`latest.json.sig`) of the key
//!   built into the program ([`PUBLIC_KEY`]); [`is_newer`] compares the signed `build_time` with the program's own.
//! - [`check_package`]: the downloaded ZIP has the size, the sha256 and the minisign signature the manifest names, and
//!   the signature is bound to the manifest's version (the `version:` field of its trusted comment, as
//!   the release signer writes it), so a signed manifest cannot pair a new version with an old archive.
//! - [`unpack`]: the ZIP goes into `.update\new\` through [`crate::bundle::extract`] (no names leaving the folder).
//! - The replacement is a journal (`.update\state.json`) written before every step ([`replace`]); [`recovery`] tells
//!   what a start finds unfinished means, [`roll_back`] and [`finish`] bring the folder to the old or the new version.
//!   `writepilot.exe` is replaced last by one rename over it, so the folder always has a program to start.
//!
//! The processes (the helper, waiting, starting, the idle check) are the application's (`app/src/updater.rs`).

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use base64::Engine as _;
use minisign_verify::{PublicKey, Signature};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::bundle::{self, ExtractError, Limits};
use crate::download::{Transport, TransportError};

/// The public key of the release signatures: base64 of the minisign public key file (generated 2026-11-14). The secret key is kept off the repository.
pub const PUBLIC_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDIwMDMwQjg5MUVCQTU2RUUKUldUdVZyb2VpUXNESUxxOGo0Vi9HbUFtRFlQaVlaNThYNjE3cFhrNlh5TjVBQzVwQ3c0cUJrbW8K";
/// The product page. Release files have separate public download addresses.
pub const PAGE_URL: &str = "https://goldenllama.lol/writepilot/";
pub const MANIFEST_URL: &str = "https://goldenllama.lol/writepilot/latest.json";
/// Test builds only: the manifest address given at compile time, so that the update from the tray can
/// be run in a test machine against a local server. A release never has it (the release build refuses it).
const TEST_UPDATE_URL: Option<&str> = option_env!("WRITEPILOT_TEST_UPDATE_URL");

/// The manifest address this build checks: [`MANIFEST_URL`], or the test address of a test build.
pub fn manifest_url() -> &'static str {
    TEST_UPDATE_URL.unwrap_or(MANIFEST_URL)
}

/// Test builds only: the public key of a throwaway test key given at compile time, so that test
/// packages are never signed with the release key. A release never has it (the release build refuses it).
const TEST_UPDATE_PUBKEY: Option<&str> = option_env!("WRITEPILOT_TEST_UPDATE_PUBKEY");

/// The key this build checks signatures with: [`PUBLIC_KEY`], or the test key of a test build. The checks themselves
/// ([`verify_manifest`], [`check_package`]) are the same in both.
pub fn update_key() -> &'static str {
    pick_key(TEST_UPDATE_PUBKEY)
}

/// [`update_key`] for a given test key (tests check both modes with it).
pub fn pick_key(test_key: Option<&'static str>) -> &'static str {
    test_key.unwrap_or(PUBLIC_KEY)
}

/// An address the updater may fetch: https always; plain http only to this computer (`127.0.0.1`, `localhost`) and
/// only in a test build (`test_build`). The signature checks do not depend on it.
pub fn address_allowed(url: &str, test_build: bool) -> bool {
    if url.starts_with("https://") {
        return true;
    }
    let host = url.strip_prefix("http://").and_then(|rest| rest.split(['/', ':', '?', '#']).next());
    test_build && matches!(host, Some("127.0.0.1" | "localhost"))
}
/// The public stable link of the latest installer.
pub const INSTALLER_URL: &str = "https://goldenllama.lol/writepilot/WritePilot-setup-x64.exe";
/// The key of the portable ZIP in the manifest's `platforms`.
pub const PLATFORM: &str = "windows-x86_64-portable";
/// The key of the installer in the manifest's `platforms`: an installed copy updates by it.
pub const SETUP_PLATFORM: &str = "windows-x86_64-setup";
/// The file next to `writepilot.exe` that makes a folder portable; the installer does not have it.
pub const PORTABLE_MARKER: &str = "portable.txt";
pub const EXE: &str = "writepilot.exe";
/// The top folder inside the portable ZIP.
pub const PACKAGE_DIR: &str = "WritePilot";
/// The folder of the update inside the program folder.
pub const UPDATE_DIR: &str = ".update";
/// Folders that get files after installation: the CUDA bundles are downloaded into `libs` on a machine with an
/// NVIDIA card, and the user may put fonts of their own into `fonts`. Their files and subfolders are replaced one by
/// one, so what the package does not have stays.
pub const MERGED_DIRS: &[&str] = &["libs", "fonts"];
/// `%TEMP%\writepilot-update-<version>.exe`: the copy of the new program that replaces the files.
pub const HELPER_PREFIX: &str = "writepilot-update-";

pub const CHECK_AFTER_START: Duration = Duration::from_secs(60);
pub const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// No keyboard or mouse input for this long, and the Rewrite window closed: the update is applied.
pub const IDLE_BEFORE_APPLY: Duration = Duration::from_secs(120);
/// What the update timer does on one look: the scheduled check and the download run whatever
/// «Update automatically» says, so «Update now» appears as soon as a version is ready; the flag only lets a ready
/// version be installed without a press, after [`IDLE_BEFORE_APPLY`] without input. An unknown choice after a
/// damaged settings file reads as off, so nothing is installed without a press then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimerStep {
    /// The scheduled check (and the download it starts) is due.
    pub check: bool,
    /// The ready version is installed without a press.
    pub install: bool,
}

/// `auto_update` — «Update automatically»; `due` — the time of the scheduled check has come; `ready` — a newer
/// version is downloaded and checked; `idle` — time without keyboard or mouse input.
pub fn timer_step(auto_update: bool, due: bool, ready: bool, idle: Duration) -> TimerStep {
    TimerStep { check: due, install: auto_update && ready && idle >= IDLE_BEFORE_APPLY }
}
/// How long the helper waits for the new program to mark itself ready before it rolls back.
pub const READY_WAIT: Duration = Duration::from_secs(90);
/// A manifest is a few hundred bytes; anything larger is not one.
pub const MAX_MANIFEST_BYTES: usize = 64 << 10;
/// The portable folder unpacks to about 300 MB in a few dozen files today.
pub const PACKAGE_LIMITS: Limits = Limits { max_total_bytes: 2 << 30, max_entries: 5000 };

/// The version and build time built into the exe by the release build. Without both (a development or test build)
/// the program does not update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Build {
    pub version: String,
    /// Unix seconds; the same number as `build_time` in the manifest of this release.
    pub build_time: u64,
}

impl Build {
    pub fn from_env(version: Option<&str>, build_time: Option<&str>) -> Option<Build> {
        let version = version?.trim();
        let build_time = build_time?.trim().parse().ok()?;
        (!version.is_empty() && build_time > 0).then(|| Build { version: version.to_string(), build_time })
    }
}

/// `latest.json`, the static update manifest format (`version`, `pub_date`, `notes`, `platforms`) plus `build_time`, `sha256` and `size`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: String,
    pub build_time: u64,
    pub pub_date: String,
    #[serde(default)]
    pub notes: String,
    pub platforms: std::collections::BTreeMap<String, Package>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Package {
    pub url: String,
    /// The content of the `.sig` file of the ZIP.
    pub signature: String,
    pub sha256: String,
    pub size: u64,
}

impl Manifest {
    pub fn portable(&self) -> Option<&Package> {
        self.platforms.get(PLATFORM)
    }
    pub fn installer(&self) -> Option<&Package> {
        self.platforms.get(SETUP_PLATFORM)
    }
    /// The package a folder updates by: the ZIP for a portable folder, the installer for an installed one.
    pub fn package_for(&self, portable: bool) -> Result<&Package, UpdateError> {
        if portable { self.portable().ok_or(UpdateError::NoPortable) } else { self.installer().ok_or(UpdateError::NoInstaller) }
    }
}

#[derive(Debug)]
pub enum UpdateError {
    /// The key built into the program cannot be read (a broken build).
    Key(String),
    /// The signature file is not a minisign signature in base64.
    SignatureFormat(String),
    /// The signature does not match the data or comes from another key.
    Signature(String),
    Manifest(String),
    NoPortable,
    /// An installed copy found a manifest without an installer (published before installers were added to it).
    NoInstaller,
    /// The ZIP's signature names another version than the manifest (or none).
    VersionNotSigned { expected: String, signed: Option<String> },
    Size { expected: u64, actual: u64 },
    Checksum { expected: String, actual: String },
    Http { status: u16 },
    Transport(String),
    /// The unpacked package has no `WritePilot\writepilot.exe`.
    NoProgram,
    Extract(ExtractError),
    Io(io::Error),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UpdateError::Key(e) => write!(f, "the built-in update key cannot be read: {e}"),
            UpdateError::SignatureFormat(e) => write!(f, "the signature is not readable: {e}"),
            UpdateError::Signature(e) => write!(f, "the signature does not match: {e}"),
            UpdateError::Manifest(e) => write!(f, "the update manifest is not valid: {e}"),
            UpdateError::NoPortable => write!(f, "the update manifest has no portable package"),
            UpdateError::NoInstaller => write!(f, "the update manifest has no installer"),
            UpdateError::VersionNotSigned { expected, signed } => {
                write!(f, "the archive is signed for version {}, the manifest says {expected}", signed.as_deref().unwrap_or("(none)"))
            }
            UpdateError::Size { expected, actual } => write!(f, "the archive has {actual} bytes, expected {expected}"),
            UpdateError::Checksum { expected, actual } => write!(f, "the archive is damaged: sha256 {actual}, expected {expected}"),
            UpdateError::Http { status } => write!(f, "the server answered with status {status}"),
            UpdateError::Transport(e) => write!(f, "no connection to the server: {e}"),
            UpdateError::NoProgram => write!(f, "the archive has no {PACKAGE_DIR}\\{EXE}"),
            UpdateError::Extract(e) => write!(f, "{e}"),
            UpdateError::Io(e) => write!(f, "disk error: {e}"),
        }
    }
}

impl std::error::Error for UpdateError {}

impl From<io::Error> for UpdateError {
    fn from(e: io::Error) -> Self {
        UpdateError::Io(e)
    }
}

impl From<ExtractError> for UpdateError {
    fn from(e: ExtractError) -> Self {
        UpdateError::Extract(e)
    }
}

fn b64_text(s: &str) -> Result<String, String> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(s.trim()).map_err(|e| e.to_string())?;
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

fn public_key(key: &str) -> Result<PublicKey, UpdateError> {
    let text = b64_text(key).map_err(UpdateError::Key)?;
    PublicKey::decode(&text).map_err(|e| UpdateError::Key(e.to_string()))
}

/// A `.sig` file of the release signer: base64 of the minisign signature text.
fn signature(sig: &str) -> Result<Signature, UpdateError> {
    let text = b64_text(sig).map_err(UpdateError::SignatureFormat)?;
    Signature::decode(&text).map_err(|e| UpdateError::SignatureFormat(e.to_string()))
}

/// The version a signature is bound to: `version:<v>` among the tab-separated fields of its trusted comment.
pub fn signed_version(sig: &Signature) -> Option<&str> {
    sig.trusted_comment().split('\t').find_map(|f| f.trim().strip_prefix("version:"))
}

/// The manifest, if `sig` is a valid signature of exactly these bytes by `key`; its portable package must be there and
/// be fetched over https.
pub fn verify_manifest(bytes: &[u8], sig: &str, key: &str) -> Result<Manifest, UpdateError> {
    let pk = public_key(key)?;
    let s = signature(sig)?;
    pk.verify(bytes, &s, false).map_err(|e| UpdateError::Signature(e.to_string()))?;
    let m: Manifest = serde_json::from_slice(bytes).map_err(|e| UpdateError::Manifest(e.to_string()))?;
    let p = m.portable().ok_or(UpdateError::NoPortable)?;
    if m.version.trim().is_empty() {
        return Err(UpdateError::Manifest("no version or no sha256".into()));
    }
    for p in std::iter::once(p).chain(m.installer()) {
        if !address_allowed(&p.url, TEST_UPDATE_URL.is_some()) {
            return Err(UpdateError::Manifest(format!("the package address is not https: {}", p.url)));
        }
        if p.sha256.len() != 64 || !p.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(UpdateError::Manifest("no version or no sha256".into()));
        }
    }
    Ok(m)
}

/// Newer = built later than this program (the signed `build_time`, not the version text).
pub fn is_newer(m: &Manifest, own: &Build) -> bool {
    m.build_time > own.build_time
}

/// Metadata shared by portable and installed releases. It is returned only after signature verification; checking
/// never fetches an archive or writes to the installation. Only the portable caller prepares an available update.
#[derive(Debug)]
pub struct CheckedRelease {
    pub manifest: Manifest,
    pub newer: bool,
}

pub fn check_release(transport: &dyn Transport, own: &Build, key: &str) -> Result<CheckedRelease, UpdateError> {
    let url = manifest_url();
    if !address_allowed(url, TEST_UPDATE_URL.is_some()) {
        return Err(UpdateError::Manifest(format!("the manifest address is not https: {url}")));
    }
    let bytes = fetch_small(transport, url)?;
    let sig = fetch_small(transport, &format!("{url}.sig"))?;
    let manifest = verify_manifest(&bytes, &String::from_utf8_lossy(&sig), key)?;
    let newer = is_newer(&manifest, own);
    Ok(CheckedRelease { manifest, newer })
}

/// The downloaded ZIP: the size, the sha256 and a valid signature by `key` bound to `version`.
pub fn check_package(path: &Path, p: &Package, version: &str, key: &str) -> Result<(), UpdateError> {
    let pk = public_key(key)?;
    let s = signature(&p.signature)?;
    let signed = signed_version(&s).map(str::to_string);
    if signed.as_deref() != Some(version) {
        return Err(UpdateError::VersionNotSigned { expected: version.to_string(), signed });
    }
    let actual = fs::metadata(path)?.len();
    if actual != p.size {
        return Err(UpdateError::Size { expected: p.size, actual });
    }
    let mut verifier = pk.verify_stream(&s).map_err(|e| UpdateError::Signature(e.to_string()))?;
    let mut hasher = Sha256::new();
    let mut file = File::open(path)?;
    let mut buf = vec![0u8; 64 << 10];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        verifier.update(&buf[..n]);
    }
    let sha: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if !sha.eq_ignore_ascii_case(p.sha256.trim()) {
        return Err(UpdateError::Checksum { expected: p.sha256.clone(), actual: sha });
    }
    verifier.finalize().map_err(|e| UpdateError::Signature(e.to_string()))
}

/// A small file over `transport` (the manifest and its signature).
pub fn fetch_small(transport: &dyn Transport, url: &str) -> Result<Vec<u8>, UpdateError> {
    let r = transport.get(url, None).map_err(|TransportError(e)| UpdateError::Transport(e))?;
    if r.status != 200 {
        return Err(UpdateError::Http { status: r.status });
    }
    let mut body = Vec::new();
    r.body.take(MAX_MANIFEST_BYTES as u64 + 1).read_to_end(&mut body).map_err(|e| UpdateError::Transport(e.to_string()))?;
    if body.len() > MAX_MANIFEST_BYTES {
        return Err(UpdateError::Manifest(format!("{url} is larger than {MAX_MANIFEST_BYTES} bytes")));
    }
    Ok(body)
}

/// A version as a file name: only the characters a file name can have.
fn safe_name(version: &str) -> String {
    version.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect()
}

/// The places of an update inside the program folder `dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub dir: PathBuf,
}

impl Paths {
    pub fn new(dir: impl Into<PathBuf>) -> Paths {
        Paths { dir: dir.into() }
    }
    pub fn update_dir(&self) -> PathBuf {
        self.dir.join(UPDATE_DIR)
    }
    /// The ZIP, named by its version (only the characters a file name can have).
    pub fn zip(&self, version: &str) -> PathBuf {
        self.update_dir().join(format!("{}.zip", safe_name(version)))
    }
    /// The installer of an installed copy, named by its version; it unpacks itself next to it, into
    /// [`Paths::new_dir`] (`/S /STAGE`, `app/installer/writepilot.nsi`).
    pub fn setup(&self, version: &str) -> PathBuf {
        self.update_dir().join(format!("{}-setup.exe", safe_name(version)))
    }
    pub fn new_dir(&self) -> PathBuf {
        self.update_dir().join("new")
    }
    /// The unpacked program: `.update\new\WritePilot`.
    pub fn package(&self) -> PathBuf {
        self.new_dir().join(PACKAGE_DIR)
    }
    pub fn old_dir(&self) -> PathBuf {
        self.update_dir().join("old")
    }
    pub fn state(&self) -> PathBuf {
        self.update_dir().join("state.json")
    }
    pub fn ready(&self) -> PathBuf {
        self.update_dir().join("ready")
    }
    pub fn lock(&self) -> PathBuf {
        self.update_dir().join("lock")
    }
    pub fn is_portable(&self) -> bool {
        self.dir.join(PORTABLE_MARKER).is_file()
    }
}

/// The lock of the update (`.update\lock`, `LockFileEx` on Windows): `None` when another process holds it. Held from
/// the preparation until the new program is confirmed; the operating system releases it when the holder ends.
pub fn try_lock(paths: &Paths) -> io::Result<Option<File>> {
    fs::create_dir_all(paths.update_dir())?;
    let f = fs::OpenOptions::new().create(true).truncate(false).write(true).open(paths.lock())?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(e)) => Err(e),
    }
}

/// After the checked installer unpacked itself (`/S /STAGE`): the program folder it left in `.update\new\`.
pub fn staged(paths: &Paths) -> Result<PathBuf, UpdateError> {
    let root = paths.package();
    if !root.join(EXE).is_file() {
        return Err(UpdateError::NoProgram);
    }
    Ok(root)
}

/// Unpacks the checked ZIP into `.update\new\` and returns the program folder inside it.
pub fn unpack(zip: &Path, paths: &Paths, sha256: &str) -> Result<PathBuf, UpdateError> {
    bundle::extract(zip, &paths.new_dir(), sha256, &PACKAGE_LIMITS, &AtomicBool::new(false))?;
    let root = paths.package();
    if !root.join(EXE).is_file() {
        return Err(UpdateError::NoProgram);
    }
    Ok(root)
}

fn names_in(dir: &Path) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for e in fs::read_dir(dir)? {
        names.push(e?.file_name().into_string().map_err(|n| io::Error::other(format!("not a Unicode name: {n:?}")))?);
    }
    Ok(names)
}

/// A name of the plan (`libs/cpu`) as a relative path.
fn rel(name: &str) -> PathBuf {
    name.split('/').collect()
}

/// The elements of the new package in the order they are replaced: the top-level ones, the subfolders of
/// [`MERGED_DIRS`] instead of those folders (`libs/cpu`, `fonts/Inter.ttf`), `writepilot.exe` last.
pub fn plan(package: &Path) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for name in names_in(package)? {
        if MERGED_DIRS.contains(&name.as_str()) && package.join(&name).is_dir() {
            names.extend(names_in(&package.join(&name))?.into_iter().map(|child| format!("{name}/{child}")));
        } else if name != EXE {
            names.push(name);
        }
    }
    if !package.join(EXE).is_file() {
        return Err(io::Error::other(format!("{} has no {EXE}", package.display())));
    }
    names.sort();
    names.push(EXE.to_string());
    Ok(names)
}

/// Where the transaction is. Written to `.update\state.json` before the step it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// The package is unpacked and checked; nothing in the program folder has changed.
    Prepared,
    /// Elements are being moved; see the items.
    Replacing,
    /// Every element is in place; the new program is being started and must write `.update\ready`.
    Started,
    /// The new program marked itself ready: only cleaning is left.
    Confirmed,
    /// The old version is being put back.
    RollingBack,
}

/// One top-level element and how far it got.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub name: String,
    /// The folder had this element before the update (known before anything of it moves).
    pub had_old: bool,
    pub step: Step,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Pending,
    /// The old element goes to `.update\old\` (moved; for `writepilot.exe` copied).
    SavingOld,
    OldSaved,
    /// The new element goes into its place.
    Placing,
    Placed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Journal {
    pub version: String,
    pub phase: Phase,
    pub items: Vec<Item>,
    /// Folders of [`MERGED_DIRS`] the old version did not have, made for the new elements (removed by a roll-back).
    #[serde(default)]
    pub created: Vec<String>,
}

impl Journal {
    pub fn load(paths: &Paths) -> io::Result<Option<Journal>> {
        match fs::read(paths.state()) {
            Ok(b) => serde_json::from_slice(&b).map(Some).map_err(io::Error::other),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Atomic: a temporary file, flushed, renamed over `state.json`.
    pub fn save(&self, paths: &Paths) -> io::Result<()> {
        let tmp = paths.update_dir().join("state.json.tmp");
        {
            let mut f = File::create(&tmp)?;
            f.write_all(&serde_json::to_vec_pretty(self).map_err(io::Error::other)?)?;
            f.sync_all()?;
        }
        fs::rename(&tmp, paths.state())
    }
}

/// Points where a test makes the transaction stop as a power loss would; the real one never stops.
pub trait Faults {
    /// Called before every journal write and every file operation; an error ends the transaction there.
    fn point(&mut self, what: &str) -> io::Result<()>;
}

pub struct NoFaults;

impl Faults for NoFaults {
    fn point(&mut self, _: &str) -> io::Result<()> {
        Ok(())
    }
}

/// The journal of a prepared update (the package unpacked and checked), saved.
pub fn prepare(paths: &Paths, version: &str) -> io::Result<Journal> {
    let items = plan(&paths.package())?.into_iter().map(|name| Item { had_old: false, name, step: Step::Pending }).collect();
    let j = Journal { version: version.to_string(), phase: Phase::Prepared, items, created: vec![] };
    j.save(paths)?;
    Ok(j)
}

fn save(j: &Journal, paths: &Paths, faults: &mut dyn Faults, what: &str) -> io::Result<()> {
    faults.point(&format!("journal {what}"))?;
    j.save(paths)
}

fn remove_any(p: &Path) -> io::Result<()> {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(p),
        Ok(_) => fs::remove_file(p),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn exists(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

/// Puts every element of the package in place, as the journal says, from wherever it stopped. Other files of the
/// program folder (not in the package) are not touched. Ends with the phase [`Phase::Started`].
pub fn replace(paths: &Paths, j: &mut Journal, faults: &mut dyn Faults) -> io::Result<()> {
    fs::create_dir_all(paths.old_dir())?;
    if j.phase == Phase::Prepared {
        j.phase = Phase::Replacing;
        save(j, paths, faults, "replacing")?;
    }
    for i in 0..j.items.len() {
        let name = j.items[i].name.clone();
        let target = paths.dir.join(rel(&name));
        let old = paths.old_dir().join(rel(&name));
        let new = paths.package().join(rel(&name));
        let exe = name == EXE;
        if let Some((parent, _)) = name.split_once('/') {
            if !paths.dir.join(parent).is_dir() {
                if !j.created.iter().any(|c| c == parent) {
                    j.created.push(parent.to_string());
                    save(j, paths, faults, &format!("{parent} created"))?;
                }
                faults.point(&format!("create {parent}"))?;
                fs::create_dir_all(paths.dir.join(parent))?;
            }
            fs::create_dir_all(paths.old_dir().join(parent))?;
        }
        if j.items[i].step == Step::Pending {
            j.items[i].had_old = exists(&target);
            j.items[i].step = Step::SavingOld;
            save(j, paths, faults, &format!("{name} saving old"))?;
        }
        if j.items[i].step == Step::SavingOld {
            if j.items[i].had_old && !exists(&old) {
                faults.point(&format!("save old {name}"))?;
                if exe {
                    // Copied, not moved: the folder keeps a program until the new one is renamed over it.
                    let tmp = paths.old_dir().join(format!("{EXE}.copying"));
                    fs::copy(&target, &tmp)?;
                    // FlushFileBuffers needs a handle open for writing on Windows (read-only: access denied).
                    fs::OpenOptions::new().write(true).open(&tmp)?.sync_all()?;
                    fs::rename(&tmp, &old)?;
                } else {
                    fs::rename(&target, &old)?;
                }
            }
            j.items[i].step = Step::OldSaved;
            save(j, paths, faults, &format!("{name} old saved"))?;
        }
        if j.items[i].step == Step::OldSaved {
            j.items[i].step = Step::Placing;
            save(j, paths, faults, &format!("{name} placing"))?;
        }
        if j.items[i].step == Step::Placing {
            if exists(&new) {
                faults.point(&format!("place {name}"))?;
                // On Windows `fs::rename` is MoveFileExW with MOVEFILE_REPLACE_EXISTING: the exe is replaced at once.
                fs::rename(&new, &target)?;
            }
            j.items[i].step = Step::Placed;
            save(j, paths, faults, &format!("{name} placed"))?;
        }
    }
    j.phase = Phase::Started;
    save(j, paths, faults, "started")
}

/// What a start or the helper does with the journal it finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    /// No update in progress.
    Nothing,
    /// Prepared but never begun: the program folder is untouched; the journal and the unpacked files are dropped.
    Abandon,
    /// The new version is in place and was confirmed: only the cleaning is left.
    Finish,
    /// The old version must be put back (needs the program not running: the helper does it).
    RollBack,
}

/// `ready`: `.update\ready` exists (the new program got up).
pub fn recovery(j: Option<&Journal>, ready: bool) -> Recovery {
    match j.map(|j| j.phase) {
        None => Recovery::Nothing,
        Some(Phase::Prepared) => Recovery::Abandon,
        Some(Phase::Replacing | Phase::RollingBack) => Recovery::RollBack,
        Some(Phase::Started) if ready => Recovery::Finish,
        Some(Phase::Started) => Recovery::RollBack,
        Some(Phase::Confirmed) => Recovery::Finish,
    }
}

/// Puts the old version back from any point of [`replace`] or of an earlier roll-back cut short; can run again. Ends
/// by removing the update folder's contents (the lock file stays).
pub fn roll_back(paths: &Paths, j: &mut Journal, faults: &mut dyn Faults) -> io::Result<()> {
    if j.phase != Phase::RollingBack {
        j.phase = Phase::RollingBack;
        save(j, paths, faults, "rolling back")?;
    }
    for it in j.items.iter().rev() {
        if it.step == Step::Pending {
            continue;
        }
        let target = paths.dir.join(rel(&it.name));
        let old = paths.old_dir().join(rel(&it.name));
        if it.name == EXE {
            // The complete copy exists only from `OldSaved` on, and the new exe is renamed over the old one only after
            // that: without the copy the folder still has the old program.
            if exists(&old) {
                faults.point("restore exe")?;
                fs::rename(&old, &target)?;
            }
            continue;
        }
        if exists(&old) {
            faults.point(&format!("restore {}", it.name))?;
            remove_any(&target)?;
            fs::rename(&old, &target)?;
        } else if !it.had_old && it.step >= Step::Placing && exists(&target) && !exists(&paths.package().join(rel(&it.name))) {
            // An element the old version did not have, already moved in from the package.
            faults.point(&format!("remove new {}", it.name))?;
            remove_any(&target)?;
        }
    }
    for dir in j.created.iter().rev() {
        // Empty by now unless something else was put there: then it stays.
        let _ = fs::remove_dir(paths.dir.join(dir));
    }
    clean(paths, faults)
}

/// The new version stays: the old elements, the package, the ZIP and the journal go (the journal last).
pub fn finish(paths: &Paths, j: &mut Journal, faults: &mut dyn Faults) -> io::Result<()> {
    if j.phase != Phase::Confirmed {
        j.phase = Phase::Confirmed;
        save(j, paths, faults, "confirmed")?;
    }
    clean(paths, faults)
}

/// Everything in `.update\` but the lock, the journal last.
pub fn clean(paths: &Paths, faults: &mut dyn Faults) -> io::Result<()> {
    let dir = paths.update_dir();
    let entries = match fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for e in entries {
        let p = e?.path();
        if p == paths.lock() || p == paths.state() {
            continue;
        }
        faults.point(&format!("clean {}", p.display()))?;
        remove_any(&p)?;
    }
    faults.point("clean journal")?;
    remove_any(&paths.state())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flag_only_decides_the_install_without_a_press() {
        let (idle, busy) = (Duration::from_secs(120), Duration::from_secs(119));
        // (auto_update, ready, idle) -> install; the check is due in every case, the flag off included
        let cases = [
            (true, true, idle, true),
            (true, true, busy, false),
            (true, false, idle, false),
            (true, false, busy, false),
            (false, true, idle, false),
            (false, true, busy, false),
            (false, false, idle, false),
            (false, false, busy, false),
        ];
        for (auto, ready, i, install) in cases {
            assert_eq!(timer_step(auto, true, ready, i), TimerStep { check: true, install }, "{auto} {ready} {i:?}");
            assert_eq!(timer_step(auto, false, ready, i), TimerStep { check: false, install }, "{auto} {ready} {i:?}");
        }
    }

    #[test]
    fn the_scheduled_check_runs_with_the_flag_off() {
        // earlier the timer checked only while «Update automatically» was on
        assert!(timer_step(false, true, false, Duration::ZERO).check);
    }

    #[test]
    fn build_needs_both_values() {
        assert_eq!(Build::from_env(Some("0.1.0-x"), Some("1794684276")), Some(Build { version: "0.1.0-x".into(), build_time: 1794684276 }));
        assert_eq!(Build::from_env(None, Some("1")), None);
        assert_eq!(Build::from_env(Some("v"), None), None);
        assert_eq!(Build::from_env(Some("v"), Some("soon")), None);
        assert_eq!(Build::from_env(Some(" "), Some("5")), None);
        assert_eq!(Build::from_env(Some("v"), Some("0")), None);
    }

    /// Without the test variable (release and ordinary builds) only https passes, and the manifest is
    /// the site's; plain http only to this computer, and only in a test build.
    #[test]
    fn plain_http_and_other_hosts_are_refused_outside_a_test_build() {
        assert_eq!(TEST_UPDATE_URL, None, "tests run without WRITEPILOT_TEST_UPDATE_URL");
        assert_eq!(TEST_UPDATE_PUBKEY, None, "tests run without WRITEPILOT_TEST_UPDATE_PUBKEY");
        assert_eq!(update_key(), PUBLIC_KEY);
        assert_eq!(manifest_url(), MANIFEST_URL);
        assert!(address_allowed(MANIFEST_URL, false));
        for url in ["http://127.0.0.1:8765/latest.json", "http://localhost/latest.json", "http://goldenllama.lol/writepilot/latest.json", "ftp://x/y", ""] {
            assert!(!address_allowed(url, false), "{url}");
        }
        assert!(address_allowed("http://127.0.0.1:8765/latest.json", true));
        assert!(address_allowed("http://localhost/releases/v/file.zip", true));
        for url in ["http://example.com/latest.json", "http://127.0.0.1@evil.example/x", "http://localhost.evil.example/x", "http://127.0.0.2/x", "file:///C:/x"] {
            assert!(!address_allowed(url, true), "{url}");
        }
    }

    #[test]
    fn recovery_by_phase() {
        let j = |phase| Journal { version: "v".into(), phase, items: vec![], created: vec![] };
        assert_eq!(recovery(None, false), Recovery::Nothing);
        assert_eq!(recovery(None, true), Recovery::Nothing);
        assert_eq!(recovery(Some(&j(Phase::Prepared)), true), Recovery::Abandon);
        assert_eq!(recovery(Some(&j(Phase::Replacing)), true), Recovery::RollBack);
        assert_eq!(recovery(Some(&j(Phase::RollingBack)), true), Recovery::RollBack);
        assert_eq!(recovery(Some(&j(Phase::Started)), false), Recovery::RollBack);
        assert_eq!(recovery(Some(&j(Phase::Started)), true), Recovery::Finish);
        assert_eq!(recovery(Some(&j(Phase::Confirmed)), false), Recovery::Finish);
    }

    #[test]
    fn zip_name_keeps_only_file_name_characters() {
        let p = Paths::new("/x");
        assert_eq!(p.zip("0.1.0-20261114-abc1234"), PathBuf::from("/x/.update/0.1.0-20261114-abc1234.zip"));
        assert_eq!(p.zip("..\\a/b"), PathBuf::from("/x/.update/.._a_b.zip"));
    }
}
