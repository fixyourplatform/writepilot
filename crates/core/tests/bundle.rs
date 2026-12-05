//! Unpacking llama.cpp bundles: a normal deflate archive, hostile names, duplicates, size and entry limits, and an
//! unpacking cut short that must not leave a directory that looks ready.

mod common;

use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use common::{Entry, entry, stored_zip, temp_dir};
use writepilot_core::bundle::{BUNDLE_LIMITS, ExtractError, Limits, MARKER, extract, is_extracted, staging_dir};

const SHA: &str = "98901e327c252875accaf2d1bf364e10e868843b0b63468baad1aa945cdc5da2";

fn write_archive(dir: &Path, bytes: &[u8]) -> std::path::PathBuf {
    let p = dir.join("bundle.zip");
    fs::write(&p, bytes).unwrap();
    p
}

fn run(bytes: &[u8], test: &str, limits: &Limits) -> (Result<(), ExtractError>, std::path::PathBuf) {
    let base = temp_dir(test);
    let archive = write_archive(&base, bytes);
    let dest = base.join("cpu");
    let r = extract(&archive, &dest, SHA, limits, &AtomicBool::new(false));
    (r, dest)
}

/// Nothing that could be mistaken for a bundle is left: no target, no staging directory.
fn assert_nothing_left(dest: &Path) {
    assert!(!dest.exists(), "{} exists after a failed unpacking", dest.display());
    assert!(!staging_dir(dest).exists(), "staging directory left behind");
    assert!(!is_extracted(dest, SHA));
}

#[test]
fn normal_deflate_archive() {
    let base = temp_dir("bundle-normal");
    let archive = base.join("llama.zip");
    {
        let mut z = zip::ZipWriter::new(fs::File::create(&archive).unwrap());
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        z.start_file("ggml-base.dll", opts).unwrap();
        z.write_all(&vec![7u8; 200_000]).unwrap();
        z.add_directory("licenses/", opts).unwrap();
        z.start_file("licenses/LICENSE-curl", opts).unwrap();
        z.write_all(b"curl license text").unwrap();
        z.finish().unwrap();
    }
    let dest = base.join("cpu");
    extract(&archive, &dest, SHA, &BUNDLE_LIMITS, &AtomicBool::new(false)).unwrap();
    assert_eq!(fs::read(dest.join("ggml-base.dll")).unwrap(), vec![7u8; 200_000]);
    assert_eq!(fs::read(dest.join("licenses").join("LICENSE-curl")).unwrap(), b"curl license text");
    assert_eq!(fs::read_to_string(dest.join(MARKER)).unwrap(), SHA);
    assert!(is_extracted(&dest, SHA));
    assert!(!is_extracted(&dest, &SHA.replace('9', "8")), "a marker of another archive is not ready");
    assert!(!staging_dir(&dest).exists());

    // A new version replaces the old directory completely: an old file does not survive.
    fs::write(dest.join("stale.dll"), b"old").unwrap();
    let zip2 = stored_zip(&[entry("llama.dll", b"new")]);
    let archive2 = write_archive(&base, &zip2);
    let sha2 = "11".repeat(32);
    extract(&archive2, &dest, &sha2, &BUNDLE_LIMITS, &AtomicBool::new(false)).unwrap();
    assert!(is_extracted(&dest, &sha2));
    assert!(!dest.join("stale.dll").exists());
    assert!(!dest.join("ggml-base.dll").exists());
    assert_eq!(fs::read(dest.join("llama.dll")).unwrap(), b"new");
}

#[test]
fn entry_leaving_the_directory_is_refused() {
    let base = temp_dir("bundle-dotdot");
    for (i, name) in ["../evil.dll", "sub/../../evil.dll", "..\\evil.dll"].iter().enumerate() {
        let bytes = stored_zip(&[entry("good.dll", b"ok"), entry(name, b"evil")]);
        let archive = write_archive(&base, &bytes);
        let dest = base.join(format!("cpu{i}"));
        let r = extract(&archive, &dest, SHA, &BUNDLE_LIMITS, &AtomicBool::new(false));
        assert!(matches!(r, Err(ExtractError::UnsafeName(ref n)) if n == name), "{name}: {r:?}");
        assert_nothing_left(&dest);
    }
    assert!(!base.join("evil.dll").exists(), "nothing was written outside");
    assert!(!base.parent().unwrap().join("evil.dll").exists());
}

#[test]
fn absolute_paths_and_drives_are_refused() {
    for (i, name) in ["/tmp/evil.dll", "\\evil.dll", "C:\\Windows\\evil.dll", "C:evil.dll", "llama.dll:stream"].iter().enumerate() {
        let bytes = stored_zip(&[entry(name, b"evil")]);
        let (r, dest) = run(&bytes, &format!("bundle-abs{i}"), &BUNDLE_LIMITS);
        assert!(matches!(r, Err(ExtractError::UnsafeName(_))), "{name}: {r:?}");
        assert_nothing_left(&dest);
    }
    assert!(!Path::new("/tmp/evil.dll").exists());
}

#[test]
fn repeated_names_are_refused() {
    // Same name in another case: one file on NTFS.
    let bytes = stored_zip(&[entry("llama.dll", b"first"), entry("LLAMA.DLL", b"second")]);
    let (r, dest) = run(&bytes, "bundle-dup-case", &BUNDLE_LIMITS);
    assert!(matches!(r, Err(ExtractError::Duplicate(ref n)) if n == "LLAMA.DLL"), "{r:?}");
    assert_nothing_left(&dest);
    // Exactly the same name twice; the zip reader may refuse it itself, either way nothing is unpacked.
    let bytes = stored_zip(&[entry("llama.dll", b"first"), entry("llama.dll", b"second")]);
    let (r, dest) = run(&bytes, "bundle-dup-same", &BUNDLE_LIMITS);
    assert!(matches!(r, Err(ExtractError::Duplicate(_) | ExtractError::Archive(_))), "{r:?}");
    assert_nothing_left(&dest);
    // A file and a directory of the same name.
    let bytes = stored_zip(&[entry("lib", b"file"), entry("lib/x.dll", b"x")]);
    let (r, dest) = run(&bytes, "bundle-dup-dir", &BUNDLE_LIMITS);
    assert!(matches!(r, Err(ExtractError::Duplicate(_))), "{r:?}");
    assert_nothing_left(&dest);
}

#[test]
fn size_and_entry_limits() {
    let big = vec![1u8; 4000];
    let bytes = stored_zip(&[entry("a.dll", &big), entry("b.dll", &big), entry("c.dll", &big)]);
    let limits = Limits { max_total_bytes: 10_000, max_entries: 100 };
    let (r, dest) = run(&bytes, "bundle-size", &limits);
    assert!(matches!(r, Err(ExtractError::TooLarge { limit: 10_000 })), "{r:?}");
    assert_nothing_left(&dest);
    // Exactly at the limit is fine.
    let limits = Limits { max_total_bytes: 12_000, max_entries: 100 };
    let (r, dest) = run(&bytes, "bundle-size-ok", &limits);
    r.unwrap();
    assert!(is_extracted(&dest, SHA));
    let limits = Limits { max_total_bytes: 1 << 20, max_entries: 2 };
    let (r, dest) = run(&bytes, "bundle-count", &limits);
    assert!(matches!(r, Err(ExtractError::TooManyEntries { limit: 2 })), "{r:?}");
    assert_nothing_left(&dest);
}

#[test]
fn damaged_entry_in_the_middle_leaves_no_ready_directory() {
    let entries = [
        entry("ggml-base.dll", b"first file is fine"),
        Entry { name: "ggml-cpu.dll", data: b"second file has a wrong checksum", crc: Some(0xDEAD_BEEF) },
        entry("llama.dll", b"third"),
    ];
    let (r, dest) = run(&stored_zip(&entries), "bundle-damaged", &BUNDLE_LIMITS);
    assert!(matches!(r, Err(ExtractError::Archive(_))), "{r:?}");
    assert_nothing_left(&dest);

    // A cut-off archive (download stopped early): not a zip any more.
    let full = stored_zip(&[entry("llama.dll", &[5u8; 5000])]);
    let (r, dest) = run(&full[..full.len() / 2], "bundle-cut", &BUNDLE_LIMITS);
    assert!(matches!(r, Err(ExtractError::Archive(_))), "{r:?}");
    assert_nothing_left(&dest);
}

#[test]
fn leftover_of_a_crash_is_not_ready_and_is_cleaned_up() {
    let base = temp_dir("bundle-crash");
    let dest = base.join("vulkan");
    // A crash in the middle of unpacking leaves only the staging directory, without a marker.
    let staging = staging_dir(&dest);
    fs::create_dir_all(&staging).unwrap();
    fs::write(staging.join("ggml-base.dll"), b"half").unwrap();
    assert!(!is_extracted(&dest, SHA));
    assert!(!is_extracted(&staging, SHA));
    let archive = write_archive(&base, &stored_zip(&[entry("llama.dll", b"whole")]));
    extract(&archive, &dest, SHA, &BUNDLE_LIMITS, &AtomicBool::new(false)).unwrap();
    assert!(is_extracted(&dest, SHA));
    assert!(!dest.join("ggml-base.dll").exists(), "the half-unpacked file is gone");
    assert!(!staging.exists());

    // A cancel stops it the same way.
    let other = base.join("cuda");
    let r = extract(&archive, &other, SHA, &BUNDLE_LIMITS, &AtomicBool::new(true));
    assert!(matches!(r, Err(ExtractError::Cancelled)), "{r:?}");
    assert_nothing_left(&other);
}
