//! Resumable, verified download of model and library files.
//!
//! Next to the target file live `<name>.part` (the bytes received so far) and `<name>.part.json` (address, size,
//! expected sha256, the server's version marker of the file and how many bytes of the part are valid). A new
//! attempt continues with a range request; if the server ignores the range or the file on the server changed, the
//! download starts over. The sha256 of the whole file is checked at the end (on resume the part already on disk
//! is read again into the hash), and only then the part becomes the target file, by one rename. A correct file
//! already in place is not downloaded again.
//!
//! The network is behind [`Transport`]; [`HttpTransport`] is the real one (ureq with rustls, no system libraries).

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Ask for the file from `start` on. `if_range` is the version marker saved with the part: a server that supports
/// it answers with the whole file when its file no longer has this marker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeRequest {
    pub start: u64,
    pub if_range: Option<String>,
}

/// `Content-Range: bytes <start>-<end>/<total>`; `total` is `None` for `*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContentRange {
    pub start: u64,
    pub end: u64,
    pub total: Option<u64>,
}

impl ContentRange {
    pub fn parse(value: &str) -> Option<Self> {
        let rest = value.trim().strip_prefix("bytes")?.trim_start();
        let (span, total) = rest.split_once('/')?;
        let (start, end) = span.split_once('-')?;
        let total = match total.trim() {
            "*" => None,
            t => Some(t.parse().ok()?),
        };
        let range = ContentRange { start: start.trim().parse().ok()?, end: end.trim().parse().ok()?, total };
        (range.end >= range.start).then_some(range)
    }
}

/// Final response after redirects.
pub struct Response {
    pub status: u16,
    pub content_length: Option<u64>,
    pub content_range: Option<ContentRange>,
    /// `ETag`, or `Last-Modified` when there is no ETag.
    pub validator: Option<String>,
    pub body: Box<dyn Read + Send>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportError(pub String);

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TransportError {}

/// A GET that follows redirects and returns the final response whatever its status.
pub trait Transport {
    fn get(&self, url: &str, range: Option<&RangeRequest>) -> Result<Response, TransportError>;
}

/// HTTP(S) through ureq: rustls with the ring provider and bundled root certificates, proxy from the environment
/// variables (`HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`). The Windows system proxy is not read.
pub struct HttpTransport {
    agent: ureq::Agent,
}

/// Time to connect and to get the response head.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// A read that brings no byte for this long ends the attempt as interrupted; the next attempt resumes (the fetcher
/// retries with a pause). Short, because the cancel flag is checked between reads: a stalled connection must not keep
/// a cancelled download alive for long.
const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// Hugging Face answers with a redirect to its CDN; a few hops are normal, a long chain is an error.
const MAX_REDIRECTS: u32 = 10;

impl HttpTransport {
    pub fn new() -> Self {
        Self::with_user_agent(concat!("WritePilot/", env!("CARGO_PKG_VERSION")))
    }

    /// The same transport with its own `User-Agent` (the update check names the release version).
    pub fn with_user_agent(user_agent: &str) -> Self {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(MAX_REDIRECTS)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_recv_response(Some(CONNECT_TIMEOUT))
            .timeout_per_read(Some(READ_TIMEOUT))
            .user_agent(user_agent)
            .build();
        HttpTransport { agent: config.into() }
    }
}

impl Default for HttpTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl Transport for HttpTransport {
    fn get(&self, url: &str, range: Option<&RangeRequest>) -> Result<Response, TransportError> {
        let mut request = self.agent.get(url);
        if let Some(range) = range {
            request = request.header("Range", format!("bytes={}-", range.start));
            if let Some(marker) = &range.if_range {
                request = request.header("If-Range", marker);
            }
        }
        let response = request.call().map_err(|e| TransportError(e.to_string()))?;
        let header = |name: &str| response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let content_length = header("content-length").and_then(|v| v.trim().parse().ok());
        let content_range = header("content-range").as_deref().and_then(ContentRange::parse);
        let validator = header("etag").or_else(|| header("last-modified"));
        let status = response.status().as_u16();
        Ok(Response {
            status,
            content_length,
            content_range,
            validator,
            body: Box::new(response.into_body().into_reader()),
        })
    }
}

/// The file to get.
#[derive(Debug, Clone, Copy)]
pub struct Target<'a> {
    pub url: &'a str,
    pub path: &'a Path,
    pub size: u64,
    /// Hex sha256 of the whole file.
    pub sha256: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Downloaded,
    /// The correct file was already in place; the network was not used.
    AlreadyPresent,
}

#[derive(Debug)]
pub enum DownloadError {
    /// The server answered with an error status (404, 5xx, ...). The part on disk, if any, is kept.
    Http { status: u16 },
    /// No answer: name resolution, connection, TLS, timeout before the response head.
    Transport(String),
    /// The connection broke in the middle of the file. The part is kept; the next attempt resumes.
    Interrupted { received: u64, reason: String },
    /// The cancel flag was set. The part is kept; the next attempt resumes.
    Cancelled { received: u64 },
    /// Another download of the same file is running (a second copy of the application): nothing was touched.
    Busy,
    /// The server's file has a different size than expected. Nothing is kept.
    SizeMismatch { expected: u64, actual: u64 },
    /// The whole file arrived but its sha256 is wrong. Nothing is kept; the next attempt starts clean.
    ChecksumMismatch { expected: String, actual: String },
    Io(io::Error),
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DownloadError::Http { status } => write!(f, "the server answered with status {status}"),
            DownloadError::Transport(e) => write!(f, "no connection to the server: {e}"),
            DownloadError::Interrupted { received, reason } => {
                write!(f, "the download broke off after {received} bytes: {reason}")
            }
            DownloadError::Cancelled { received } => write!(f, "the download was cancelled after {received} bytes"),
            DownloadError::Busy => write!(f, "this file is already being downloaded by another copy of WritePilot"),
            DownloadError::SizeMismatch { expected, actual } => {
                write!(f, "the file on the server has {actual} bytes, expected {expected}")
            }
            DownloadError::ChecksumMismatch { expected, actual } => {
                write!(f, "the downloaded file is damaged: sha256 {actual}, expected {expected}")
            }
            DownloadError::Io(e) => write!(f, "disk error: {e}"),
        }
    }
}

impl std::error::Error for DownloadError {}

impl From<io::Error> for DownloadError {
    fn from(e: io::Error) -> Self {
        DownloadError::Io(e)
    }
}

impl From<TransportError> for DownloadError {
    fn from(e: TransportError) -> Self {
        DownloadError::Transport(e.0)
    }
}

/// Record saved next to the part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PartState {
    url: String,
    size: u64,
    sha256: String,
    validator: Option<String>,
    received: u64,
}

/// The state is saved at least this often while bytes arrive (and always when an attempt ends), so a crash loses
/// at most this much.
const SAVE_EVERY: u64 = 8 << 20;
const BUFFER: usize = 64 << 10;

pub fn part_path(path: &Path) -> PathBuf {
    with_suffix(path, ".part")
}

pub fn state_path(path: &Path) -> PathBuf {
    with_suffix(path, ".part.json")
}

/// The file locked for the whole of one download of `path`. It stays on disk: deleting it while another copy has it
/// open would let a third copy lock a new file and write beside the second.
pub fn lock_path(path: &Path) -> PathBuf {
    with_suffix(path, ".lock")
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// One download attempt. `progress(received, total)` is called as bytes arrive; `cancel` is checked before every
/// read, so another thread can stop the attempt. On `Interrupted`, `Cancelled` and `Http` the part stays for the
/// next attempt.
pub fn download(
    transport: &dyn Transport,
    target: &Target<'_>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Outcome, DownloadError> {
    // One writer per file. The lock is the operating system's (released when the process ends in any way, so a crash
    // leaves no stale lock) and is held from the check of the finished file to its rename. With the single writer
    // guaranteed, the sha256 is computed over the bytes as they are written; without the lock a second copy truncated
    // the part under the first one, whose hash of the stream then matched while the file on disk held zeros.
    if let Some(dir) = target.path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir)?;
    }
    let lock = OpenOptions::new().create(true).truncate(false).write(true).open(lock_path(target.path))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Err(DownloadError::Busy),
        Err(fs::TryLockError::Error(e)) => return Err(DownloadError::Io(e)),
    }
    let expected_sha = target.sha256.to_ascii_lowercase();
    if target.path.exists() {
        if fs::metadata(target.path)?.len() == target.size
            && hash_file(target.path, target.size, cancel)?.as_deref() == Some(expected_sha.as_str())
        {
            progress(target.size, target.size);
            return Ok(Outcome::AlreadyPresent);
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(DownloadError::Cancelled { received: 0 });
        }
        // Something else under our name: the wrong version or a damaged file.
        fs::remove_file(target.path)?;
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(DownloadError::Cancelled { received: 0 });
    }

    let mut state = load_state(target, &expected_sha).unwrap_or_else(|| {
        discard_part(target.path);
        PartState {
            url: target.url.to_owned(),
            size: target.size,
            sha256: expected_sha.clone(),
            validator: None,
            received: 0,
        }
    });

    if state.received == target.size {
        // Everything arrived before, the process ended before the check: verify without the network.
        return receive(target, &expected_sha, state, Box::new(io::empty()), cancel, progress);
    }

    // At most two requests: a resume, then a fresh start if the resume showed that the server file changed.
    let response = loop {
        let range = (state.received > 0)
            .then(|| RangeRequest { start: state.received, if_range: state.validator.clone() });
        let response = transport.get(target.url, range.as_ref())?;
        match (response.status, range.is_some()) {
            (206, true) => {
                let Some(cr) = response.content_range else {
                    restart(target, &mut state);
                    continue;
                };
                if let Some(total) = cr.total.filter(|&t| t != target.size) {
                    discard_part(target.path);
                    return Err(DownloadError::SizeMismatch { expected: target.size, actual: total });
                }
                let changed = matches!((&state.validator, &response.validator), (Some(a), Some(b)) if a != b);
                if cr.start != state.received || changed {
                    restart(target, &mut state);
                    continue;
                }
                if response.validator.is_some() {
                    state.validator = response.validator.clone();
                }
                break response;
            }
            (200, _) => {
                // A fresh download, or the server ignored the range, or its file changed (If-Range answered with
                // the whole file): in every case the body is the whole file from byte 0.
                if state.received > 0 {
                    discard_part(target.path);
                }
                if let Some(len) = response.content_length.filter(|&l| l != target.size) {
                    discard_part(target.path);
                    return Err(DownloadError::SizeMismatch { expected: target.size, actual: len });
                }
                state.received = 0;
                state.validator = response.validator.clone();
                break response;
            }
            (416, true) => {
                restart(target, &mut state);
                continue;
            }
            (status, _) => return Err(DownloadError::Http { status }),
        }
    };

    receive(target, &expected_sha, state, response.body, cancel, progress)
}

/// Forget the part and ask for the whole file.
fn restart(target: &Target<'_>, state: &mut PartState) {
    discard_part(target.path);
    state.received = 0;
    state.validator = None;
}

fn receive(
    target: &Target<'_>,
    expected_sha: &str,
    mut state: PartState,
    mut body: Box<dyn Read + Send>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Outcome, DownloadError> {
    let part = part_path(target.path);
    let mut file = OpenOptions::new().create(true).read(true).write(true).truncate(false).open(&part)?;
    let mut hasher = Sha256::new();
    if state.received > 0 {
        // The part may be longer than the saved count (crash between write and save): only the counted bytes count.
        file.set_len(state.received)?;
        hash_prefix(&mut file, state.received, &mut hasher)?;
    } else {
        file.set_len(0)?;
    }
    file.seek(SeekFrom::Start(state.received))?;
    save_state(target.path, &state)?;
    progress(state.received, target.size);

    let mut buf = vec![0u8; BUFFER];
    let mut saved = state.received;
    loop {
        if cancel.load(Ordering::Relaxed) {
            persist(target.path, &file, &state)?;
            return Err(DownloadError::Cancelled { received: state.received });
        }
        let n = match body.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                persist(target.path, &file, &state)?;
                if cancel.load(Ordering::Relaxed) {
                    return Err(DownloadError::Cancelled { received: state.received });
                }
                return Err(DownloadError::Interrupted { received: state.received, reason: e.to_string() });
            }
        };
        let after = state.received + n as u64;
        if after > target.size {
            drop(file);
            discard_part(target.path);
            return Err(DownloadError::SizeMismatch { expected: target.size, actual: after });
        }
        file.write_all(&buf[..n])?;
        hasher.update(&buf[..n]);
        state.received = after;
        if state.received - saved >= SAVE_EVERY {
            persist(target.path, &file, &state)?;
            saved = state.received;
        }
        progress(state.received, target.size);
    }
    if state.received < target.size {
        persist(target.path, &file, &state)?;
        return Err(DownloadError::Interrupted {
            received: state.received,
            reason: "the server closed the connection before the end of the file".into(),
        });
    }

    file.sync_all()?;
    drop(file);
    let actual = hex(&hasher.finalize());
    if actual != expected_sha {
        discard_part(target.path);
        return Err(DownloadError::ChecksumMismatch { expected: expected_sha.to_owned(), actual });
    }
    fs::rename(&part, target.path)?;
    // The target is complete; a leftover state file would only be discarded by the next attempt.
    let _ = fs::remove_file(state_path(target.path));
    Ok(Outcome::Downloaded)
}

/// The saved state, if it belongs to this target and its part is on disk with at least the counted bytes.
fn load_state(target: &Target<'_>, expected_sha: &str) -> Option<PartState> {
    let text = fs::read_to_string(state_path(target.path)).ok()?;
    let state: PartState = serde_json::from_str(&text).ok()?;
    let part_len = fs::metadata(part_path(target.path)).ok()?.len();
    (state.url == target.url
        && state.size == target.size
        && state.sha256 == expected_sha
        && state.received <= target.size
        && part_len >= state.received)
        .then_some(state)
}

/// Data first, then the record that counts it: the record never claims bytes that are not on disk.
fn persist(path: &Path, file: &File, state: &PartState) -> io::Result<()> {
    file.sync_data()?;
    save_state(path, state)
}

fn save_state(path: &Path, state: &PartState) -> io::Result<()> {
    let final_path = state_path(path);
    let tmp = with_suffix(&final_path, ".tmp");
    let json = serde_json::to_vec(state).map_err(io::Error::other)?;
    fs::write(&tmp, json)?;
    fs::rename(&tmp, &final_path)
}

fn discard_part(path: &Path) {
    // Missing files are the normal case here; any other failure shows up when the part is opened again.
    let _ = fs::remove_file(part_path(path));
    let _ = fs::remove_file(state_path(path));
}

fn hash_prefix(file: &mut File, len: u64, hasher: &mut Sha256) -> io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    let mut buf = vec![0u8; BUFFER];
    let mut left = len;
    while left > 0 {
        let want = left.min(BUFFER as u64) as usize;
        file.read_exact(&mut buf[..want])?;
        hasher.update(&buf[..want]);
        left -= want as u64;
    }
    Ok(())
}

/// sha256 of a file of known length; `None` when cancelled.
fn hash_file(path: &Path, len: u64, cancel: &AtomicBool) -> io::Result<Option<String>> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; BUFFER];
    let mut left = len;
    while left > 0 {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let want = left.min(BUFFER as u64) as usize;
        file.read_exact(&mut buf[..want])?;
        hasher.update(&buf[..want]);
        left -= want as u64;
    }
    Ok(Some(hex(&hasher.finalize())))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_range_parsing() {
        assert_eq!(
            ContentRange::parse("bytes 100-199/1000"),
            Some(ContentRange { start: 100, end: 199, total: Some(1000) })
        );
        assert_eq!(ContentRange::parse("bytes 0-0/*"), Some(ContentRange { start: 0, end: 0, total: None }));
        assert_eq!(ContentRange::parse("bytes 200-100/1000"), None);
        assert_eq!(ContentRange::parse("items 1-2/3"), None);
        assert_eq!(ContentRange::parse("bytes */1000"), None);
    }

    #[test]
    fn side_files() {
        let p = Path::new("/models/gemma.gguf");
        assert_eq!(part_path(p), PathBuf::from("/models/gemma.gguf.part"));
        assert_eq!(state_path(p), PathBuf::from("/models/gemma.gguf.part.json"));
    }

    #[test]
    fn hex_digest() {
        assert_eq!(
            hex(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
