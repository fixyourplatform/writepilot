//! Getting the files the engine needs on this machine: the llama.cpp bundles and the chosen model.
//!
//! [`plan`] lists what must be on disk for a machine and a model (the processor and Vulkan bundles come
//! with the application; CUDA and its runtime, about 0.6 GB, only on a machine with an NVIDIA card). [`missing`] says
//! which of those are not ready without touching the network. [`fetch`] gets the missing ones with
//! [`crate::download::download`], repeating a failed attempt after a growing pause, unpacks the bundles
//! ([`crate::bundle`]) and reports progress over all files as events (for the tray icon and the first-run window).
//!
//! A model counts as ready when a stamp next to it (`<file>.verified.json`) records the expected sha256 together with
//! the size and modification time the file had when its hash was checked; a file without a matching stamp is hashed
//! again (no network if it is correct). A bundle counts as ready when its directory has the marker of its archive.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::bundle::{self, BUNDLE_LIMITS, ExtractError};
use crate::catalog::{BundleKind, CatalogModel, LibraryBundle, library_bundle};
use crate::download::{self, DownloadError, Outcome, Target, Transport};
use crate::hardware::Hardware;
use crate::select::{Accelerator, accelerator_order};

/// Where the application keeps its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// llama.cpp bundles: `<libs>/<bundle dir>` unpacked, `<libs>/_archives/<file>` while an archive is downloaded.
    pub libs: PathBuf,
    /// Model files under their catalog file names.
    pub models: PathBuf,
}

impl Layout {
    pub fn bundle_dir(&self, bundle: &LibraryBundle) -> PathBuf {
        self.libs.join(bundle.dir)
    }

    pub fn archive_path(&self, bundle: &LibraryBundle) -> PathBuf {
        self.libs.join("_archives").join(bundle.file)
    }

    pub fn model_path(&self, model: &CatalogModel) -> PathBuf {
        self.models.join(model.hf_file)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemKind {
    /// A zip archive downloaded to `archive` and unpacked into `dir`; the archive is deleted after unpacking.
    Bundle { archive: PathBuf, dir: PathBuf },
    Model { path: PathBuf },
}

/// One file to have on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// Short name for events and errors: the catalog id of the model or the bundle file name.
    pub name: String,
    pub url: String,
    pub size: u64,
    /// Lowercase hex sha256 of the downloaded file.
    pub sha256: String,
    pub kind: ItemKind,
}

impl Item {
    pub fn bundle(layout: &Layout, bundle: &LibraryBundle) -> Item {
        Item {
            name: bundle.file.to_string(),
            url: bundle.url(),
            size: bundle.size_bytes,
            sha256: bundle.sha256.to_string(),
            kind: ItemKind::Bundle { archive: layout.archive_path(bundle), dir: layout.bundle_dir(bundle) },
        }
    }

    pub fn model(layout: &Layout, model: &CatalogModel) -> Item {
        Item {
            name: model.id.to_string(),
            url: model.url(),
            size: model.size_bytes,
            sha256: model.sha256.to_string(),
            kind: ItemKind::Model { path: layout.model_path(model) },
        }
    }

    /// The file the downloader writes.
    pub fn download_path(&self) -> &Path {
        match &self.kind {
            ItemKind::Bundle { archive, .. } => archive,
            ItemKind::Model { path } => path,
        }
    }

    /// Ready without hashing: a bundle directory with its marker, a model with a matching stamp.
    pub fn is_ready(&self) -> bool {
        match &self.kind {
            ItemKind::Bundle { dir, .. } => bundle::is_extracted(dir, &self.sha256),
            ItemKind::Model { path } => stamp_matches(path, &self.sha256, self.size),
        }
    }
}

/// Bundles a machine needs: the processor and Vulkan ones always, CUDA with its runtime when the accelerator order of
/// the machine has CUDA (a discrete NVIDIA card or one of unknown kind, `select::accelerator_order`).
pub fn needed_bundles(hw: &Hardware) -> Vec<BundleKind> {
    let mut kinds = vec![BundleKind::Cpu, BundleKind::Vulkan];
    if accelerator_order(hw).iter().any(|d| d.accelerator == Accelerator::Cuda) {
        kinds.extend([BundleKind::Cuda, BundleKind::Cudart]);
    }
    kinds
}

/// The CUDA bundle imports the Visual C++ runtime ([`bundle::VC_RUNTIME`]) but its archive does not carry it, and the
/// installer brings the runtime only with the processor and Vulkan bundles. Once the CUDA bundle is
/// unpacked, the files missing in it are copied from the processor bundle. Without an unpacked CUDA bundle nothing
/// happens. The runtime bundle (`cudart`) needs none of them: its DLLs import only Windows.
pub fn complete_vc_runtime(layout: &Layout) -> std::io::Result<bundle::Added> {
    let cuda = library_bundle(BundleKind::Cuda);
    let dir = layout.bundle_dir(cuda);
    if !bundle::is_extracted(&dir, cuda.sha256) {
        return Ok(bundle::Added::default());
    }
    bundle::add_files(&dir, &layout.bundle_dir(library_bundle(BundleKind::Cpu)), &bundle::VC_RUNTIME)
}

/// Everything that must be on disk for this machine and this model: bundles first, the model last.
pub fn plan(layout: &Layout, hw: &Hardware, model: &CatalogModel) -> Vec<Item> {
    let mut items: Vec<Item> = needed_bundles(hw).into_iter().map(|k| Item::bundle(layout, library_bundle(k))).collect();
    items.push(Item::model(layout, model));
    items
}

/// The items that are not ready, in order. Does not touch the network and does not hash.
pub fn missing(items: &[Item]) -> Vec<Item> {
    items.iter().filter(|i| !i.is_ready()).cloned().collect()
}

/// Repeats of a failed download attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retry {
    /// Attempts per file, the first one included.
    pub attempts: u32,
    pub first_pause: Duration,
    /// Each pause is this many times the previous one, up to `max_pause`.
    pub factor: u32,
    pub max_pause: Duration,
}

impl Default for Retry {
    /// 6 attempts with pauses 2, 4, 8, 16, 32 s: about a minute of a dropped connection is waited out, and every
    /// attempt resumes where the previous one stopped.
    fn default() -> Self {
        Retry { attempts: 6, first_pause: Duration::from_secs(2), factor: 2, max_pause: Duration::from_secs(60) }
    }
}

impl Retry {
    /// The pause before attempt `next` (2 = the first repeat).
    pub fn pause_before(&self, next: u32) -> Duration {
        let mut pause = self.first_pause;
        for _ in 2..next {
            pause = pause.saturating_mul(self.factor).min(self.max_pause);
        }
        pause.min(self.max_pause)
    }
}

/// Whether another attempt can help. A missing file (404 and other client errors), a damaged download and a file of
/// the wrong size will not get better by asking again; a dropped connection, a timeout and a server error may.
pub fn is_retryable(e: &DownloadError) -> bool {
    match e {
        DownloadError::Transport(_) | DownloadError::Interrupted { .. } => true,
        DownloadError::Http { status } => *status >= 500 || *status == 408 || *status == 429,
        DownloadError::Cancelled { .. }
        | DownloadError::Busy
        | DownloadError::SizeMismatch { .. }
        | DownloadError::ChecksumMismatch { .. }
        | DownloadError::Io(_) => false,
    }
}

/// Progress of [`fetch`]. Byte counts over all files are for the files that were missing when the fetch began.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum FetchEvent {
    /// Bytes of `item` arrived (or were found on disk on resume).
    Progress { item: String, received: u64, total: u64, all_received: u64, all_total: u64 },
    /// Attempt `attempt` of `item` failed; the next one starts after `pause_ms`.
    Retrying { item: String, attempt: u32, pause_ms: u64, reason: String },
    Unpacking { item: String },
    Ready { item: String },
}

#[derive(Debug)]
pub enum FetchError {
    Cancelled,
    /// A download failed for good: an error that a repeat cannot fix, or the last allowed attempt.
    Download { item: String, attempts: u32, error: DownloadError },
    Unpack { item: String, error: ExtractError },
    Io { item: String, error: std::io::Error },
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FetchError::Cancelled => write!(f, "the download was cancelled"),
            FetchError::Download { item, attempts, error } => write!(f, "{item}: {error} (attempts: {attempts})"),
            FetchError::Unpack { item, error } => write!(f, "{item}: {error}"),
            FetchError::Io { item, error } => write!(f, "{item}: disk error: {error}"),
        }
    }
}

impl std::error::Error for FetchError {}

/// Waits `pause` unless `cancel` is set first; `false` if cancelled.
fn pause(pause: Duration, cancel: &AtomicBool) -> bool {
    let end = Instant::now() + pause;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        std::thread::sleep(left.min(Duration::from_millis(10)));
    }
}

/// Makes every item of `items` ready: downloads what is missing (with repeats per [`Retry`]), unpacks bundles and
/// stamps models. Items already ready are skipped without the network. `cancel` stops a download, a pause between
/// attempts and unpacking.
pub fn fetch(
    items: &[Item],
    transport: &dyn Transport,
    cancel: &AtomicBool,
    retry: &Retry,
    events: &mut dyn FnMut(FetchEvent),
) -> Result<(), FetchError> {
    let todo = missing(items);
    let all_total: u64 = todo.iter().map(|i| i.size).sum();
    let mut done_bytes = 0u64;
    for item in &todo {
        if cancel.load(Ordering::Relaxed) {
            return Err(FetchError::Cancelled);
        }
        let io_err = |error| FetchError::Io { item: item.name.clone(), error };
        if let Some(parent) = item.download_path().parent() {
            fs::create_dir_all(parent).map_err(io_err)?;
        }
        let target = Target { url: &item.url, path: item.download_path(), size: item.size, sha256: &item.sha256 };
        let mut attempt = 1;
        loop {
            let mut progress = |received: u64, total: u64| {
                events(FetchEvent::Progress {
                    item: item.name.clone(),
                    received,
                    total,
                    all_received: done_bytes + received,
                    all_total,
                })
            };
            match download::download(transport, &target, cancel, &mut progress) {
                Ok(Outcome::Downloaded | Outcome::AlreadyPresent) => break,
                Err(DownloadError::Cancelled { .. }) => return Err(FetchError::Cancelled),
                Err(error) if is_retryable(&error) && attempt < retry.attempts => {
                    attempt += 1;
                    let wait = retry.pause_before(attempt);
                    events(FetchEvent::Retrying {
                        item: item.name.clone(),
                        attempt: attempt - 1,
                        pause_ms: wait.as_millis() as u64,
                        reason: error.to_string(),
                    });
                    if !pause(wait, cancel) {
                        return Err(FetchError::Cancelled);
                    }
                }
                Err(error) => return Err(FetchError::Download { item: item.name.clone(), attempts: attempt, error }),
            }
        }
        match &item.kind {
            ItemKind::Bundle { archive, dir } => {
                events(FetchEvent::Unpacking { item: item.name.clone() });
                match bundle::extract(archive, dir, &item.sha256, &BUNDLE_LIMITS, cancel) {
                    Ok(()) => {}
                    Err(ExtractError::Cancelled) => return Err(FetchError::Cancelled),
                    Err(error) => return Err(FetchError::Unpack { item: item.name.clone(), error }),
                }
                // The unpacked directory carries the marker now; the archive is only taking space.
                fs::remove_file(archive).map_err(io_err)?;
            }
            ItemKind::Model { path } => write_stamp(path, &item.sha256).map_err(io_err)?,
        }
        done_bytes += item.size;
        events(FetchEvent::Ready { item: item.name.clone() });
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    sha256: String,
    size: u64,
    modified_ns: u128,
}

pub fn stamp_path(model: &Path) -> PathBuf {
    let mut name = model.as_os_str().to_owned();
    name.push(".verified.json");
    PathBuf::from(name)
}

fn file_stamp(path: &Path, sha256: &str) -> std::io::Result<Stamp> {
    let meta = fs::metadata(path)?;
    let modified_ns = meta.modified()?.duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    Ok(Stamp { sha256: sha256.to_ascii_lowercase(), size: meta.len(), modified_ns })
}

/// Records that `path` has the given sha256 as it is now (call right after the hash was checked).
fn write_stamp(path: &Path, sha256: &str) -> std::io::Result<()> {
    let stamp = file_stamp(path, sha256)?;
    let json = serde_json::to_vec(&stamp).map_err(std::io::Error::other)?;
    let final_path = stamp_path(path);
    let mut tmp = final_path.as_os_str().to_owned();
    tmp.push(".tmp");
    fs::write(&tmp, json)?;
    fs::rename(&tmp, &final_path)
}

fn stamp_matches(path: &Path, sha256: &str, size: u64) -> bool {
    let Ok(text) = fs::read(stamp_path(path)) else { return false };
    let Ok(saved) = serde_json::from_slice::<Stamp>(&text) else { return false };
    file_stamp(path, sha256).is_ok_and(|now| now == saved && now.size == size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cuda_bundle_gets_the_runtime_of_the_processor_bundle() {
        let base = std::env::temp_dir().join(format!("wp-fetch-vcrt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let layout = Layout { libs: base.join("libs"), models: base.join("models") };
        let (cuda, cpu, cudart) = (
            layout.bundle_dir(library_bundle(BundleKind::Cuda)),
            layout.bundle_dir(library_bundle(BundleKind::Cpu)),
            layout.bundle_dir(library_bundle(BundleKind::Cudart)),
        );
        for d in [&cuda, &cpu, &cudart] {
            fs::create_dir_all(d).unwrap();
        }
        for f in bundle::VC_RUNTIME {
            fs::write(cpu.join(f), f).unwrap();
        }
        // Not unpacked yet (no marker, or the marker of another archive): nothing is copied.
        assert_eq!(complete_vc_runtime(&layout).unwrap(), bundle::Added::default());
        fs::write(cuda.join(bundle::MARKER), "0000").unwrap();
        assert_eq!(complete_vc_runtime(&layout).unwrap(), bundle::Added::default());
        assert!(!cuda.join("vcruntime140.dll").exists());

        fs::write(cuda.join(bundle::MARKER), library_bundle(BundleKind::Cuda).sha256).unwrap();
        let added = complete_vc_runtime(&layout).unwrap();
        assert_eq!(added.copied, bundle::VC_RUNTIME);
        for f in bundle::VC_RUNTIME {
            assert_eq!(fs::read_to_string(cuda.join(f)).unwrap(), f);
            assert!(!cudart.join(f).exists(), "cudart needs no runtime");
        }
        assert!(Item::bundle(&layout, library_bundle(BundleKind::Cuda)).is_ready(), "the bundle stays ready");
        assert_eq!(complete_vc_runtime(&layout).unwrap().present.len(), 3);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn pauses_grow_up_to_the_limit() {
        let r = Retry { attempts: 8, first_pause: Duration::from_secs(2), factor: 2, max_pause: Duration::from_secs(10) };
        let pauses: Vec<u64> = (2..=7).map(|n| r.pause_before(n).as_secs()).collect();
        assert_eq!(pauses, [2, 4, 8, 10, 10, 10]);
        let d = Retry::default();
        assert_eq!((2..=6).map(|n| d.pause_before(n).as_secs()).collect::<Vec<_>>(), [2, 4, 8, 16, 32]);
    }

    #[test]
    fn what_is_retried() {
        assert!(is_retryable(&DownloadError::Transport("refused".into())));
        assert!(is_retryable(&DownloadError::Interrupted { received: 5, reason: "reset".into() }));
        assert!(is_retryable(&DownloadError::Http { status: 503 }));
        assert!(is_retryable(&DownloadError::Http { status: 429 }));
        assert!(!is_retryable(&DownloadError::Http { status: 404 }));
        assert!(!is_retryable(&DownloadError::Http { status: 403 }));
        assert!(!is_retryable(&DownloadError::ChecksumMismatch { expected: "a".into(), actual: "b".into() }));
        assert!(!is_retryable(&DownloadError::SizeMismatch { expected: 1, actual: 2 }));
        assert!(!is_retryable(&DownloadError::Cancelled { received: 0 }));
        assert!(!is_retryable(&DownloadError::Busy));
    }
}
