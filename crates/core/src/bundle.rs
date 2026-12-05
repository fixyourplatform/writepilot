//! Unpacking of a llama.cpp library bundle (a zip archive of the release) into its own directory.
//!
//! The archive is unpacked into a fresh staging directory next to the target, a marker with the archive's sha256 is
//! written last, and the staging directory becomes the target by one rename. A bundle directory therefore either has
//! the marker of the archive it came from or it is not a finished bundle: an unpacking cut short by an error, a crash
//! or a power loss never looks ready.
//!
//! Entries are checked before anything is written: no way out of the directory (`..`, absolute paths, drive letters,
//! alternate data streams), no names Windows cannot keep apart or would map to a device (`CON`, trailing dots), no two
//! entries with the same path (compared case-insensitively, as on NTFS), no links, no encrypted entries. The unpacked
//! size is counted from the bytes actually written, not from the sizes the archive claims.

use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Name of the marker file inside a finished bundle directory; it holds the sha256 of the archive.
pub const MARKER: &str = ".writepilot-bundle";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Sum of unpacked bytes of all entries.
    pub max_total_bytes: u64,
    pub max_entries: usize,
}

/// Limits for the llama.cpp bundles of the pinned release: the largest one (the CUDA runtime) unpacks to 548 MB in
/// 3 files, the others to at most 223 MB in 53 files.
pub const BUNDLE_LIMITS: Limits = Limits { max_total_bytes: 1 << 30, max_entries: 1000 };

#[derive(Debug)]
pub enum ExtractError {
    /// The archive is not a readable zip file, or an entry is damaged (wrong checksum, cut short).
    Archive(String),
    /// An entry name that would leave the directory or that Windows cannot store as given.
    UnsafeName(String),
    /// Two entries with the same path.
    Duplicate(String),
    /// A link, an encrypted entry or another entry kind a bundle never has.
    Unsupported(String),
    TooLarge { limit: u64 },
    TooManyEntries { limit: usize },
    Cancelled,
    Io(io::Error),
}

impl fmt::Display for ExtractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExtractError::Archive(e) => write!(f, "the archive is damaged: {e}"),
            ExtractError::UnsafeName(n) => write!(f, "the archive has an entry with an unsafe name: {n:?}"),
            ExtractError::Duplicate(n) => write!(f, "the archive has two entries named {n:?}"),
            ExtractError::Unsupported(n) => write!(f, "the archive has an entry of an unsupported kind: {n:?}"),
            ExtractError::TooLarge { limit } => write!(f, "the archive unpacks to more than {limit} bytes"),
            ExtractError::TooManyEntries { limit } => write!(f, "the archive has more than {limit} entries"),
            ExtractError::Cancelled => write!(f, "unpacking was cancelled"),
            ExtractError::Io(e) => write!(f, "disk error while unpacking: {e}"),
        }
    }
}

impl std::error::Error for ExtractError {}

impl From<io::Error> for ExtractError {
    fn from(e: io::Error) -> Self {
        ExtractError::Io(e)
    }
}

impl From<zip::result::ZipError> for ExtractError {
    fn from(e: zip::result::ZipError) -> Self {
        match e {
            zip::result::ZipError::Io(e) if e.kind() != io::ErrorKind::InvalidData && e.kind() != io::ErrorKind::UnexpectedEof => {
                ExtractError::Io(e)
            }
            other => ExtractError::Archive(other.to_string()),
        }
    }
}

/// Whether `dir` is a finished bundle unpacked from the archive with this sha256.
pub fn is_extracted(dir: &Path, archive_sha256: &str) -> bool {
    fs::read_to_string(dir.join(MARKER)).is_ok_and(|m| m.trim().eq_ignore_ascii_case(archive_sha256.trim()))
}

/// The files of the Visual C++ runtime that the DLLs of the llama.cpp release import besides Windows itself (read
/// from the import tables of every DLL of the processor, Vulkan and CUDA bundles). A clean Windows lacks
/// them, and `vc_redist` needs administrator rights, so they lie next to the libraries.
pub const VC_RUNTIME: [&str; 3] = ["vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll"];

/// What [`add_files`] did with each name.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Added {
    pub copied: Vec<String>,
    /// Already in the directory.
    pub present: Vec<String>,
    /// Neither in the directory nor in the source.
    pub not_in_source: Vec<String>,
}

/// The entry of `dir` named `name`, compared case-insensitively as on NTFS.
fn find_entry(dir: &Path, name: &str) -> io::Result<Option<PathBuf>> {
    for e in fs::read_dir(dir)? {
        let e = e?;
        if e.file_name().to_string_lossy().eq_ignore_ascii_case(name) {
            return Ok(Some(e.path()));
        }
    }
    Ok(None)
}

/// Copies each of `names` from `from` into the bundle directory `dir` when `dir` has no file of that name. A copy is
/// written under a temporary name and renamed when complete, so a copy cut short never leaves a short file under the
/// real name. The marker of the bundle is not touched: [`is_extracted`] stays as it was.
pub fn add_files(dir: &Path, from: &Path, names: &[&str]) -> io::Result<Added> {
    let mut added = Added::default();
    for &name in names {
        if find_entry(dir, name)?.is_some() {
            added.present.push(name.to_string());
            continue;
        }
        let source = match fs::metadata(from) {
            Ok(_) => find_entry(from, name)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let Some(source) = source else {
            added.not_in_source.push(name.to_string());
            continue;
        };
        let part = dir.join(format!(".{name}.part"));
        fs::copy(&source, &part)?;
        // Flushing needs a handle with write access on Windows (FlushFileBuffers).
        fs::OpenOptions::new().write(true).open(&part)?.sync_all()?;
        fs::rename(&part, dir.join(name))?;
        added.copied.push(name.to_string());
    }
    Ok(added)
}

/// The staging directory used while unpacking into `dir`.
pub fn staging_dir(dir: &Path) -> PathBuf {
    let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    dir.with_file_name(format!(".{name}.unpacking"))
}

/// Checks one entry name and turns it into a relative path. Both `/` and `\` separate components. A trailing
/// separator marks a directory and is not part of the result.
pub fn safe_path(name: &str) -> Result<PathBuf, ExtractError> {
    let unsafe_name = || ExtractError::UnsafeName(name.to_string());
    let normalized = name.replace('\\', "/");
    let trimmed = normalized.strip_suffix('/').unwrap_or(&normalized);
    if trimmed.is_empty() || trimmed.starts_with('/') {
        return Err(unsafe_name());
    }
    let mut path = PathBuf::new();
    for part in trimmed.split('/') {
        let bad_char = part.chars().any(|c| c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'));
        if part.is_empty() || part == "." || part == ".." || bad_char || part.ends_with(['.', ' ']) || is_device_name(part) {
            return Err(unsafe_name());
        }
        path.push(part);
    }
    Ok(path)
}

/// `CON`, `NUL`, `COM1`... with or without an extension: Windows opens the device instead of a file.
fn is_device_name(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).trim_end().to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit()
            && stem.as_bytes()[3] != b'0')
}

/// Unpacks `archive` into `dir` as described in the module documentation. `archive_sha256` goes into the marker (the
/// caller has verified the archive against it). An existing `dir` is replaced only after the new content is complete.
/// `cancel` is checked between and inside entries.
pub fn extract(archive: &Path, dir: &Path, archive_sha256: &str, limits: &Limits, cancel: &AtomicBool) -> Result<(), ExtractError> {
    let staging = staging_dir(dir);
    remove_dir_if_present(&staging)?;
    let result = unpack(archive, &staging, archive_sha256, limits, cancel);
    if let Err(e) = result {
        // The staging directory never counts as a bundle; removing it only saves space.
        let _ = fs::remove_dir_all(&staging);
        return Err(e);
    }
    remove_dir_if_present(dir)?;
    if let Err(e) = fs::rename(&staging, dir) {
        let _ = fs::remove_dir_all(&staging);
        return Err(e.into());
    }
    Ok(())
}

fn remove_dir_if_present(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Number of entries the end-of-central-directory record declares (the zip64 record when the archive has one).
fn declared_entries(archive: &Path) -> Result<u64, ExtractError> {
    let mut file = File::open(archive)?;
    let len = file.metadata()?.len();
    // The record is 22 bytes plus a comment of at most 65535 bytes, at the very end.
    let tail_len = len.min(22 + 65535);
    file.seek(SeekFrom::Start(len - tail_len))?;
    let mut tail = vec![0u8; tail_len as usize];
    file.read_exact(&mut tail)?;
    let damaged = || ExtractError::Archive("no end of central directory record".into());
    let at = (0..tail.len().saturating_sub(21)).rev().find(|&i| tail[i..i + 4] == [0x50, 0x4b, 0x05, 0x06]).ok_or_else(damaged)?;
    let u16_at = |b: &[u8], i: usize| u64::from(u16::from_le_bytes([b[i], b[i + 1]]));
    let count = u16_at(&tail, at + 10);
    if count != 0xFFFF {
        return Ok(count);
    }
    // zip64: a 20-byte locator right before the record points at the zip64 end record, whose total count is at 32.
    let loc = at.checked_sub(20).filter(|&l| tail[l..l + 4] == [0x50, 0x4b, 0x06, 0x07]).ok_or_else(damaged)?;
    let offset = u64::from_le_bytes(tail[loc + 8..loc + 16].try_into().map_err(|_| damaged())?);
    file.seek(SeekFrom::Start(offset))?;
    let mut rec = [0u8; 40];
    file.read_exact(&mut rec)?;
    if rec[..4] != [0x50, 0x4b, 0x06, 0x06] {
        return Err(damaged());
    }
    Ok(u64::from_le_bytes(rec[32..40].try_into().map_err(|_| damaged())?))
}

fn unpack(archive: &Path, staging: &Path, archive_sha256: &str, limits: &Limits, cancel: &AtomicBool) -> Result<(), ExtractError> {
    let mut zip = zip::ZipArchive::new(File::open(archive)?)?;
    // The zip reader keeps one entry per name: two records with the same name in the central directory show up as
    // one. Compare with the count the archive itself declares.
    let declared = declared_entries(archive)?;
    if declared > limits.max_entries as u64 || zip.len() > limits.max_entries {
        return Err(ExtractError::TooManyEntries { limit: limits.max_entries });
    }
    if declared != zip.len() as u64 {
        return Err(ExtractError::Duplicate(format!("{declared} records for {} distinct names", zip.len())));
    }
    // Every name is checked before the first byte is written.
    let mut seen = HashSet::new();
    let mut entries = Vec::with_capacity(zip.len());
    for i in 0..zip.len() {
        let entry = zip.by_index_raw(i)?;
        let name = entry.name().to_string();
        let path = safe_path(&name)?;
        if entry.encrypted() || entry.is_symlink() {
            return Err(ExtractError::Unsupported(name));
        }
        let key = path.to_string_lossy().replace('\\', "/").to_lowercase();
        if !seen.insert(key) {
            return Err(ExtractError::Duplicate(name));
        }
        entries.push((path, entry.is_dir()));
    }
    // A file and a directory of the same name (`a` and `a/b`) also collide.
    for (path, is_dir) in &entries {
        if !is_dir {
            let prefix = format!("{}/", path.to_string_lossy().replace('\\', "/").to_lowercase());
            if seen.iter().any(|k| k.starts_with(&prefix)) {
                return Err(ExtractError::Duplicate(path.to_string_lossy().into_owned()));
            }
        }
    }

    fs::create_dir_all(staging)?;
    let mut left = limits.max_total_bytes;
    let mut buf = vec![0u8; 64 << 10];
    for (i, (path, is_dir)) in entries.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(ExtractError::Cancelled);
        }
        let target = staging.join(path);
        if *is_dir {
            fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut entry = zip.by_index(i)?;
        let mut out = File::create(&target)?;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(ExtractError::Cancelled);
            }
            let n = match entry.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                // The zip reader reports a wrong checksum and a cut-off stream as read errors.
                Err(e) => return Err(ExtractError::Archive(format!("{}: {e}", path.display()))),
            };
            if n as u64 > left {
                return Err(ExtractError::TooLarge { limit: limits.max_total_bytes });
            }
            left -= n as u64;
            out.write_all(&buf[..n])?;
        }
        out.sync_all()?;
    }
    let mut marker = File::create(staging.join(MARKER))?;
    marker.write_all(archive_sha256.trim().to_ascii_lowercase().as_bytes())?;
    marker.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(safe_path("ggml-base.dll").unwrap(), PathBuf::from("ggml-base.dll"));
        assert_eq!(safe_path("sub/dir/file.txt").unwrap(), Path::new("sub").join("dir").join("file.txt"));
        assert_eq!(safe_path("sub\\file.txt").unwrap(), Path::new("sub").join("file.txt"));
        assert_eq!(safe_path("dir/").unwrap(), PathBuf::from("dir"));
        for bad in [
            "../evil.dll",
            "a/../../evil.dll",
            "..\\evil.dll",
            "/etc/passwd",
            "\\Windows\\evil.dll",
            "C:/Windows/evil.dll",
            "C:evil.dll",
            "file.dll:stream",
            "a//b",
            "./a",
            "",
            "/",
            "CON",
            "nul.txt",
            "dir/COM1.dll",
            "lpt9",
            "trailing.",
            "trailing ",
            "a\u{0}b",
            "what?.dll",
        ] {
            assert!(matches!(safe_path(bad), Err(ExtractError::UnsafeName(_))), "{bad:?} accepted");
        }
        // Names that only look like devices are fine.
        for ok in ["console.dll", "COM0", "COM10", "nullable.txt", "LPT.txt"] {
            assert!(safe_path(ok).is_ok(), "{ok:?} refused");
        }
    }

    #[test]
    fn runtime_files_are_added_next_to_a_bundle() {
        let base = std::env::temp_dir().join(format!("wp-bundle-add-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (cuda, cpu) = (base.join("cuda-13.4"), base.join("cpu"));
        fs::create_dir_all(&cuda).unwrap();
        fs::create_dir_all(&cpu).unwrap();
        fs::write(cuda.join(MARKER), "ab").unwrap();
        fs::write(cuda.join("ggml-cuda.dll"), "lib").unwrap();
        // The installer's own copies; one of them named in another case.
        fs::write(cpu.join("vcruntime140.dll"), "vcrt").unwrap();
        fs::write(cpu.join("VCRUNTIME140_1.dll"), "vcrt1").unwrap();
        fs::write(cpu.join("msvcp140.dll"), "msvcp").unwrap();

        let a = add_files(&cuda, &cpu, &VC_RUNTIME).unwrap();
        assert_eq!(a.copied, ["vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll"]);
        assert!(a.present.is_empty() && a.not_in_source.is_empty());
        assert_eq!(fs::read_to_string(cuda.join("vcruntime140.dll")).unwrap(), "vcrt");
        assert_eq!(fs::read_to_string(cuda.join("vcruntime140_1.dll")).unwrap(), "vcrt1");
        assert_eq!(fs::read_to_string(cuda.join("msvcp140.dll")).unwrap(), "msvcp");
        assert!(is_extracted(&cuda, "ab"), "the marker must survive");
        // No temporary file is left.
        let mut names: Vec<String> = fs::read_dir(&cuda).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, [MARKER, "ggml-cuda.dll", "msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"]);

        // A second call copies nothing and does not overwrite a file already there (even in another case).
        fs::write(cuda.join("msvcp140.dll"), "own").unwrap();
        let again = add_files(&cuda, &cpu, &VC_RUNTIME).unwrap();
        assert!(again.copied.is_empty());
        assert_eq!(again.present.len(), 3);
        assert_eq!(fs::read_to_string(cuda.join("msvcp140.dll")).unwrap(), "own");

        // A source without the files, or no source directory at all: nothing copied, the names reported.
        fs::remove_file(cuda.join("vcruntime140.dll")).unwrap();
        fs::remove_file(cpu.join("vcruntime140.dll")).unwrap();
        let missing = add_files(&cuda, &cpu, &VC_RUNTIME).unwrap();
        assert_eq!((missing.copied.len(), missing.not_in_source.clone()), (0, vec!["vcruntime140.dll".to_string()]));
        let none = add_files(&cuda, &base.join("absent"), &VC_RUNTIME).unwrap();
        assert_eq!(none.not_in_source, ["vcruntime140.dll"]);
        assert!(!cuda.join("vcruntime140.dll").exists());
        // The bundle directory itself must exist.
        assert!(add_files(&base.join("no-bundle"), &cpu, &VC_RUNTIME).is_err());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn marker_and_staging() {
        let base = std::env::temp_dir().join(format!("wp-bundle-unit-{}", std::process::id()));
        let dir = base.join("cpu");
        fs::create_dir_all(&dir).unwrap();
        assert!(!is_extracted(&dir, "ab"));
        fs::write(dir.join(MARKER), "ab\n").unwrap();
        assert!(is_extracted(&dir, "AB"));
        assert!(!is_extracted(&dir, "cd"));
        assert_eq!(staging_dir(&dir), base.join(".cpu.unpacking"));
        fs::remove_dir_all(&base).unwrap();
    }
}
