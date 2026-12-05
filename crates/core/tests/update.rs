//! Update of the portable version: the signed manifest and the package against the fixtures of
//! tests/data/update (signed with a throwaway key, `make.sh`), and the replacement journal stopped at
//! every point as a power loss would, then recovered.

mod common;

use std::collections::BTreeMap;
use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use common::{sha256_hex, temp_dir};
use writepilot_core::bundle::ExtractError;
use writepilot_core::download::{RangeRequest, Response, Transport, TransportError};
use writepilot_core::update::{
    self, Build, Faults, Journal, NoFaults, Paths, Phase, Recovery, UpdateError, check_package, is_newer, recovery,
    verify_manifest,
};

const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/update");
const V1: &str = "0.1.0-20261114-aaaaaaa";
const V2: &str = "0.2.0-20261120-bbbbbbb";

fn data(name: &str) -> Vec<u8> {
    fs::read(Path::new(DATA).join(name)).unwrap()
}

fn text(name: &str) -> String {
    String::from_utf8(data(name)).unwrap()
}

fn key() -> String {
    text("test-key.pub")
}

fn manifest() -> update::Manifest {
    verify_manifest(&data("latest.json"), &text("latest.json.sig"), &key()).unwrap()
}

#[test]
fn signed_manifest_is_read() {
    let m = manifest();
    assert_eq!(m.version, V2);
    assert_eq!(m.build_time, 1_800_000_000);
    assert_eq!(m.notes, "Test notes");
    assert_eq!(m.portable().unwrap().size, fs::metadata(Path::new(DATA).join("v2.zip")).unwrap().len());
}

#[test]
fn forged_manifest_with_an_old_archive_and_a_future_build_time_is_refused() {
    // The forged manifest would be "newer" than anything, but the only signature is the one of latest.json.
    let r = verify_manifest(&data("forged.json"), &text("latest.json.sig"), &key());
    assert!(matches!(r, Err(UpdateError::Signature(_))), "{r:?}");
}

#[test]
fn one_changed_byte_of_the_manifest_is_refused() {
    let mut b = data("latest.json");
    let at = b.windows(10).position(|w| w == b"1800000000").unwrap();
    b[at] = b'9';
    assert!(matches!(verify_manifest(&b, &text("latest.json.sig"), &key()), Err(UpdateError::Signature(_))));
}

#[test]
fn manifest_signed_by_another_key_is_refused() {
    // The release key of the program did not sign the fixtures.
    let r = verify_manifest(&data("latest.json"), &text("latest.json.sig"), update::PUBLIC_KEY);
    assert!(matches!(r, Err(UpdateError::Signature(_))), "{r:?}");
}

#[test]
fn unsigned_or_garbled_signature_is_refused() {
    for sig in ["", "not base64 !!", "aGVsbG8="] {
        let r = verify_manifest(&data("latest.json"), sig, &key());
        assert!(matches!(r, Err(UpdateError::SignatureFormat(_))), "{sig:?}: {r:?}");
    }
}

#[test]
fn built_in_key_is_readable() {
    // A broken constant would make every check fail with Key: decode the release key itself.
    let r = verify_manifest(b"{}", &text("latest.json.sig"), update::PUBLIC_KEY);
    assert!(!matches!(r, Err(UpdateError::Key(_))), "{r:?}");
}

#[test]
fn newer_is_the_signed_build_time() {
    let m = manifest();
    assert!(is_newer(&m, &Build { version: "9.9.9".into(), build_time: 1_799_999_999 }));
    assert!(!is_newer(&m, &Build { version: "0.0.1".into(), build_time: 1_800_000_000 }));
    assert!(!is_newer(&m, &Build { version: V2.into(), build_time: 1_900_000_000 }));
}

/// Only the two small signed metadata files are available. Any attempted package download fails this transport.
struct MetadataTransport {
    calls: RefCell<Vec<String>>,
    manifest: Vec<u8>,
    manifest_status: u16,
    signature: Vec<u8>,
    signature_status: u16,
}

impl MetadataTransport {
    fn signed() -> Self {
        Self { calls: RefCell::new(Vec::new()), manifest: data("latest.json"), manifest_status: 200,
            signature: data("latest.json.sig"), signature_status: 200 }
    }
}

impl Transport for MetadataTransport {
    fn get(&self, url: &str, range: Option<&RangeRequest>) -> Result<Response, TransportError> {
        assert!(range.is_none());
        self.calls.borrow_mut().push(url.to_string());
        let (status, body) = if url == update::MANIFEST_URL {
            (self.manifest_status, self.manifest.clone())
        } else if url == format!("{}.sig", update::MANIFEST_URL) {
            (self.signature_status, self.signature.clone())
        } else {
            panic!("a metadata check must not fetch an installer/archive: {url}");
        };
        Ok(Response { status, content_length: Some(body.len() as u64), content_range: None, validator: None,
            body: Box::new(io::Cursor::new(body)) })
    }
}

#[test]
fn release_check_authenticates_metadata_before_comparing_without_downloading_a_package() {
    for (time, newer) in [(1_799_999_999, true), (1_800_000_000, false), (1_900_000_000, false)] {
        let transport = MetadataTransport::signed();
        let own = Build { version: "version labels do not determine age".into(), build_time: time };
        let checked = update::check_release(&transport, &own, &key()).unwrap();
        assert_eq!(checked.manifest.version, V2);
        assert_eq!(checked.newer, newer);
        assert_eq!(*transport.calls.borrow(), [update::MANIFEST_URL.to_string(), format!("{}.sig", update::MANIFEST_URL)]);
    }
}

#[test]
fn release_check_never_returns_untrusted_version_metadata() {
    let own = Build { version: V1.into(), build_time: 1 };
    let mut forged = MetadataTransport::signed();
    forged.manifest = data("forged.json");
    assert!(matches!(update::check_release(&forged, &own, &key()), Err(UpdateError::Signature(_))));
    let mut unsigned = MetadataTransport::signed();
    unsigned.signature.clear();
    assert!(matches!(update::check_release(&unsigned, &own, &key()), Err(UpdateError::SignatureFormat(_))));
    let oversized = MetadataTransport { manifest: vec![b' '; update::MAX_MANIFEST_BYTES + 1], ..MetadataTransport::signed() };
    assert!(matches!(update::check_release(&oversized, &own, &key()), Err(UpdateError::Manifest(_))));
    assert_eq!(oversized.calls.borrow().len(), 1);
}

#[test]
fn release_check_reports_http_failures_for_manifest_and_signature() {
    let own = Build { version: V1.into(), build_time: 1 };
    let denied = MetadataTransport { manifest_status: 401, ..MetadataTransport::signed() };
    assert!(matches!(update::check_release(&denied, &own, &key()), Err(UpdateError::Http { status: 401 })));
    assert_eq!(denied.calls.borrow().len(), 1);
    let unavailable = MetadataTransport { signature_status: 503, ..MetadataTransport::signed() };
    assert!(matches!(update::check_release(&unavailable, &own, &key()), Err(UpdateError::Http { status: 503 })));
    assert_eq!(unavailable.calls.borrow().len(), 2);
}

fn copy_to(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, data(name)).unwrap();
    p
}

#[test]
fn package_of_the_manifest_passes() {
    let dir = temp_dir("update-package-ok");
    let zip = copy_to(&dir, "v2.zip");
    check_package(&zip, manifest().portable().unwrap(), V2, &key()).unwrap();
}

/// A package and a manifest signed by a key other than the build's are refused in both modes: a release
/// build (the release key) and a test build (a throwaway test key of its own); the test key passes only its own files.
#[test]
fn files_signed_by_another_key_are_refused_in_release_and_test_builds() {
    // Another throwaway test key (public half only): not the key of the fixtures.
    const OTHER_TEST_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEJCRTIyREQ4MEZCOTMyNTMKUldSVE1ya1AyQzNpdXlnTlMxamx5UnM5dXZVWnRMRENFdWNQaUlJRlllUWhkalArQm9PcWZTRk0K";
    let dir = temp_dir("update-package-other-key");
    let zip = copy_to(&dir, "v2.zip");
    let m = manifest();
    assert_eq!(update::update_key(), update::PUBLIC_KEY, "tests are built without WRITEPILOT_TEST_UPDATE_PUBKEY");
    for k in [update::pick_key(None), update::pick_key(Some(OTHER_TEST_KEY))] {
        let r = check_package(&zip, m.portable().unwrap(), V2, k);
        assert!(matches!(r, Err(UpdateError::Signature(_))), "{r:?}");
        let r = verify_manifest(&data("latest.json"), &text("latest.json.sig"), k);
        assert!(matches!(r, Err(UpdateError::Signature(_))), "{r:?}");
    }
    let own: &'static str = Box::leak(key().into_boxed_str());
    check_package(&zip, m.portable().unwrap(), V2, update::pick_key(Some(own))).unwrap();
}

/// An installed copy updates by the installer of the manifest, checked like the ZIP (size, sha256, a
/// signature by the build's key bound to the version); the ZIP's signature, another key or a changed byte is refused.
#[test]
fn installer_of_the_manifest_is_checked_like_the_archive() {
    let dir = temp_dir("update-installer");
    let setup = copy_to(&dir, "v2-setup.exe");
    let m = manifest();
    let p = m.package_for(false).unwrap();
    assert_eq!(p, m.installer().unwrap());
    assert_eq!(m.package_for(true).unwrap(), m.portable().unwrap());
    check_package(&setup, p, V2, &key()).unwrap();
    let r = check_package(&setup, p, V2, update::PUBLIC_KEY);
    assert!(matches!(r, Err(UpdateError::Signature(_))), "{r:?}");
    // the ZIP's valid signature does not pass for the installer's bytes
    let swapped = update::Package { signature: m.portable().unwrap().signature.clone(), ..p.clone() };
    let r = check_package(&setup, &swapped, V2, &key());
    assert!(matches!(r, Err(UpdateError::Signature(_))), "{r:?}");
    let r = check_package(&setup, p, V1, &key());
    assert!(matches!(r, Err(UpdateError::VersionNotSigned { .. })), "{r:?}");
    let mut b = data("v2-setup.exe");
    b[0] ^= 1;
    fs::write(&setup, &b).unwrap();
    let r = check_package(&setup, p, V2, &key());
    assert!(matches!(r, Err(UpdateError::Checksum { .. })), "{r:?}");
    // a manifest of the earlier releases has no installer: an installed copy reports it, a portable one goes on
    let mut old = m.clone();
    old.platforms.remove(update::SETUP_PLATFORM);
    assert!(matches!(old.package_for(false), Err(UpdateError::NoInstaller)));
    assert!(old.package_for(true).is_ok());
    let paths = Paths::new(&dir);
    assert_eq!(paths.setup("0.2.0/x"), dir.join(".update").join("0.2.0_x-setup.exe"));
    assert!(matches!(update::staged(&paths), Err(UpdateError::NoProgram)));
    fs::create_dir_all(paths.package()).unwrap();
    fs::write(paths.package().join("writepilot.exe"), b"exe").unwrap();
    assert_eq!(update::staged(&paths).unwrap(), paths.package());
}

#[test]
fn archive_signed_for_another_version_is_refused() {
    // A correctly signed old archive offered under the new version.
    let dir = temp_dir("update-package-version");
    let zip = copy_to(&dir, "v1.zip");
    let forged: update::Manifest = serde_json::from_slice(&data("forged.json")).unwrap();
    let r = check_package(&zip, forged.portable().unwrap(), V2, &key());
    match r {
        Err(UpdateError::VersionNotSigned { expected, signed }) => {
            assert_eq!(expected, V2);
            assert_eq!(signed.as_deref(), Some(V1));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn changed_archive_with_a_matching_sha256_is_refused_by_the_signature() {
    let dir = temp_dir("update-package-changed");
    let zip = copy_to(&dir, "v2.zip");
    let mut b = fs::read(&zip).unwrap();
    let at = b.windows(6).position(|w| w == b"exe v2").unwrap_or(b.len() / 2);
    b[at] ^= 0x20;
    fs::write(&zip, &b).unwrap();
    let mut p = manifest().portable().unwrap().clone();
    p.sha256 = sha256_hex(&b);
    let r = check_package(&zip, &p, V2, &key());
    assert!(matches!(r, Err(UpdateError::Signature(_))), "{r:?}");
    // And with the manifest's sha256 the checksum already fails.
    let r = check_package(&zip, manifest().portable().unwrap(), V2, &key());
    assert!(matches!(r, Err(UpdateError::Checksum { .. } | UpdateError::Signature(_))), "{r:?}");
}

#[test]
fn short_archive_is_refused_by_the_size() {
    let dir = temp_dir("update-package-size");
    let zip = copy_to(&dir, "v2.zip");
    let b = fs::read(&zip).unwrap();
    fs::write(&zip, &b[..b.len() - 1]).unwrap();
    let r = check_package(&zip, manifest().portable().unwrap(), V2, &key());
    assert!(matches!(r, Err(UpdateError::Size { .. })), "{r:?}");
}

#[test]
fn archive_with_paths_out_of_the_folder_is_not_unpacked() {
    let dir = temp_dir("update-evil");
    let paths = Paths::new(dir.join("WritePilot"));
    fs::create_dir_all(paths.update_dir()).unwrap();
    let zip = paths.update_dir().join("evil.zip");
    fs::write(&zip, data("evil.zip")).unwrap();
    // The signature is fine: only the unpacking refuses it.
    let evil = update::Package {
        url: "https://x/evil.zip".into(),
        signature: text("evil.zip.sig"),
        sha256: sha256_hex(&data("evil.zip")),
        size: data("evil.zip").len() as u64,
    };
    check_package(&zip, &evil, V2, &key()).unwrap();
    let r = update::unpack(&zip, &paths, &evil.sha256);
    assert!(matches!(r, Err(UpdateError::Extract(ExtractError::UnsafeName(_)))), "{r:?}");
    assert!(!dir.join("evil.txt").exists() && !paths.update_dir().join("evil.txt").exists());
    assert!(!paths.new_dir().exists());
}

/// Every file under `dir` (not `.update`) with its content.
fn snapshot(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(base: &Path, d: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for e in fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            let rel = p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
            if rel == update::UPDATE_DIR {
                continue;
            }
            if p.is_dir() {
                out.insert(format!("{rel}/"), vec![]);
                walk(base, &p, out);
            } else {
                out.insert(rel, fs::read(&p).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

/// A portable folder of the old version with a file of the user's and a file only the old version had, and the new
/// package unpacked and prepared.
fn prepared(test: &str) -> (Paths, Journal, BTreeMap<String, Vec<u8>>) {
    let base = temp_dir(test);
    let paths = Paths::new(base.join("WritePilot"));
    let d = &paths.dir;
    fs::create_dir_all(d.join("libs/cpu")).unwrap();
    fs::write(d.join("writepilot.exe"), "exe v1").unwrap();
    fs::write(d.join("writepilot-engine.exe"), "engine v1").unwrap();
    fs::write(d.join("libs/cpu/ggml.dll"), "dll v1").unwrap();
    fs::write(d.join("libs/cpu/old-only.dll"), "old only").unwrap();
    // A bundle the program downloaded itself (CUDA on an NVIDIA machine): not in the package, it stays.
    fs::create_dir_all(d.join("libs/cuda-13.4")).unwrap();
    fs::write(d.join("libs/cuda-13.4/ggml-cuda.dll"), "downloaded").unwrap();
    fs::write(d.join("portable.txt"), "portable\r\n").unwrap();
    fs::write(d.join("my notes.txt"), "the user's").unwrap();
    let before = snapshot(d);
    let zip = paths.zip(V2);
    fs::create_dir_all(paths.update_dir()).unwrap();
    fs::write(&zip, data("v2.zip")).unwrap();
    let p = manifest().portable().unwrap().clone();
    check_package(&zip, &p, V2, &key()).unwrap();
    update::unpack(&zip, &paths, &p.sha256).unwrap();
    let j = update::prepare(&paths, V2).unwrap();
    (paths, j, before)
}

fn expected_new(before: &BTreeMap<String, Vec<u8>>) -> BTreeMap<String, Vec<u8>> {
    let mut m = BTreeMap::new();
    // Elements the package has replace the old ones whole (libs/cpu with its old-only.dll goes); others stay, also
    // the downloaded bundle in libs/.
    m.insert("my notes.txt".to_string(), before["my notes.txt"].clone());
    m.insert("libs/cuda-13.4/".to_string(), vec![]);
    m.insert("libs/cuda-13.4/ggml-cuda.dll".to_string(), b"downloaded".to_vec());
    for (k, v) in [
        ("writepilot.exe", "exe v2"),
        ("writepilot-engine.exe", "engine v2"),
        ("libs/", ""),
        ("libs/cpu/", ""),
        ("libs/cpu/ggml.dll", "dll v2"),
        ("libs/vulkan/", ""),
        ("libs/vulkan/ggml-vulkan.dll", "vk v2"),
        ("fonts/", ""),
        ("fonts/Inter.ttf", "font v2"),
        ("new-in-v2.txt", "only in v2"),
        ("portable.txt", "portable\r\n"),
    ] {
        m.insert(k.to_string(), v.as_bytes().to_vec());
    }
    m
}

/// Only the lock file is left in `.update`.
fn assert_update_dir_clean(paths: &Paths) {
    let left: Vec<_> = fs::read_dir(paths.update_dir()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert!(left.iter().all(|n| n == "lock"), "left in .update: {left:?}");
}

#[test]
fn plan_puts_the_exe_last() {
    let (_paths, j, _) = prepared("update-plan");
    let names: Vec<_> = j.items.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(
        names,
        ["fonts/Inter.ttf", "libs/cpu", "libs/vulkan", "new-in-v2.txt", "portable.txt", "writepilot-engine.exe", "writepilot.exe"]
    );
    assert_eq!(j.phase, Phase::Prepared);
}

#[test]
fn whole_update_then_finish() {
    let (paths, mut j, before) = prepared("update-whole");
    let _lock = update::try_lock(&paths).unwrap().expect("lock free");
    update::replace(&paths, &mut j, &mut NoFaults).unwrap();
    assert_eq!(j.phase, Phase::Started);
    assert_eq!(snapshot(&paths.dir), expected_new(&before));
    assert_eq!(fs::read(paths.old_dir().join("writepilot.exe")).unwrap(), b"exe v1");
    // The new program marked itself ready.
    fs::write(paths.ready(), "").unwrap();
    let loaded = Journal::load(&paths).unwrap().unwrap();
    assert_eq!(recovery(Some(&loaded), paths.ready().exists()), Recovery::Finish);
    update::finish(&paths, &mut j, &mut NoFaults).unwrap();
    assert_eq!(snapshot(&paths.dir), expected_new(&before));
    assert_update_dir_clean(&paths);
    assert_eq!(Journal::load(&paths).unwrap(), None);
}

#[test]
fn no_ready_mark_means_roll_back() {
    let (paths, mut j, before) = prepared("update-not-ready");
    update::replace(&paths, &mut j, &mut NoFaults).unwrap();
    let mut loaded = Journal::load(&paths).unwrap().unwrap();
    assert_eq!(recovery(Some(&loaded), false), Recovery::RollBack);
    update::roll_back(&paths, &mut loaded, &mut NoFaults).unwrap();
    assert_eq!(snapshot(&paths.dir), before);
    assert_update_dir_clean(&paths);
}

/// Stops at point number `at` (counting from 0); counts all points when `at` is `None`.
struct StopAt {
    at: Option<usize>,
    seen: usize,
    names: Vec<String>,
}

impl Faults for StopAt {
    fn point(&mut self, what: &str) -> io::Result<()> {
        let n = self.seen;
        self.seen += 1;
        self.names.push(what.to_string());
        if Some(n) == self.at { Err(io::Error::other(format!("power lost at {what}"))) } else { Ok(()) }
    }
}

fn stop_at(at: Option<usize>) -> StopAt {
    StopAt { at, seen: 0, names: vec![] }
}

/// What a start finds after the stop, done as the helper does it (no ready mark: the new program never got up).
fn recover(paths: &Paths) {
    let j = Journal::load(paths).unwrap();
    match recovery(j.as_ref(), paths.ready().exists()) {
        Recovery::Nothing => {}
        Recovery::Abandon => update::clean(paths, &mut NoFaults).unwrap(),
        Recovery::RollBack => update::roll_back(paths, &mut j.unwrap(), &mut NoFaults).unwrap(),
        Recovery::Finish => update::finish(paths, &mut j.unwrap(), &mut NoFaults).unwrap(),
    }
}

#[test]
fn stop_at_every_point_of_the_replacement_comes_back_to_the_old_version() {
    let (paths, mut j, _) = prepared("update-count");
    let mut count = stop_at(None);
    update::replace(&paths, &mut j, &mut count).unwrap();
    assert!(count.seen > 20, "{:?}", count.names);
    for at in 0..count.seen {
        let (paths, mut j, before) = prepared(&format!("update-stop-{at}"));
        let r = update::replace(&paths, &mut j, &mut stop_at(Some(at)));
        assert!(r.is_err(), "point {at} ({}) did not stop", count.names[at]);
        // The folder always has a program to start.
        assert!(paths.dir.join("writepilot.exe").is_file(), "no exe after a stop at {}", count.names[at]);
        recover(&paths);
        assert_eq!(snapshot(&paths.dir), before, "after a stop at {}", count.names[at]);
        assert_update_dir_clean(&paths);
    }
}

#[test]
fn stop_inside_the_roll_back_and_again() {
    let (paths, mut j, _) = prepared("update-rb-count");
    update::replace(&paths, &mut j, &mut NoFaults).unwrap();
    let mut count = stop_at(None);
    update::roll_back(&paths, &mut j, &mut count).unwrap();
    assert!(count.seen > 5, "{:?}", count.names);
    for at in 0..count.seen {
        let (paths, mut j, before) = prepared(&format!("update-rb-stop-{at}"));
        update::replace(&paths, &mut j, &mut NoFaults).unwrap();
        let mut loaded = Journal::load(&paths).unwrap().unwrap();
        assert!(update::roll_back(&paths, &mut loaded, &mut stop_at(Some(at))).is_err());
        assert!(paths.dir.join("writepilot.exe").is_file());
        recover(&paths);
        assert_eq!(snapshot(&paths.dir), before, "after a stop at {}", count.names[at]);
        assert_update_dir_clean(&paths);
    }
}

#[test]
fn stop_inside_the_cleaning_after_confirmation_keeps_the_new_version() {
    let (paths, mut j, before) = prepared("update-fin-count");
    update::replace(&paths, &mut j, &mut NoFaults).unwrap();
    fs::write(paths.ready(), "").unwrap();
    let mut count = stop_at(None);
    update::finish(&paths, &mut j.clone(), &mut count).unwrap();
    for at in 0..count.seen {
        let (paths, mut j, _) = prepared(&format!("update-fin-stop-{at}"));
        update::replace(&paths, &mut j, &mut NoFaults).unwrap();
        fs::write(paths.ready(), "").unwrap();
        assert!(update::finish(&paths, &mut j, &mut stop_at(Some(at))).is_err());
        recover(&paths);
        assert_eq!(snapshot(&paths.dir), expected_new(&before), "after a stop at {}", count.names[at]);
        assert_update_dir_clean(&paths);
    }
}

#[test]
fn second_holder_of_the_lock_is_refused() {
    let base = temp_dir("update-lock");
    let paths = Paths::new(&base);
    let first = update::try_lock(&paths).unwrap();
    assert!(first.is_some());
    assert!(update::try_lock(&paths).unwrap().is_none());
    drop(first);
    assert!(update::try_lock(&paths).unwrap().is_some());
}

#[test]
fn portable_only_with_the_marker() {
    let base = temp_dir("update-portable");
    let paths = Paths::new(&base);
    assert!(!paths.is_portable());
    fs::write(base.join(update::PORTABLE_MARKER), "portable").unwrap();
    assert!(paths.is_portable());
}

#[test]
fn folder_without_libs_gets_it_and_a_roll_back_removes_it() {
    let (paths, _, _) = prepared("update-no-libs");
    fs::remove_dir_all(paths.dir.join("libs")).unwrap();
    let before = snapshot(&paths.dir);
    let mut j = update::prepare(&paths, V2).unwrap();
    let mut count = stop_at(None);
    update::replace(&paths, &mut j, &mut count).unwrap();
    assert_eq!(fs::read(paths.dir.join("libs/cpu/ggml.dll")).unwrap(), b"dll v2");
    assert_eq!(j.created, ["fonts", "libs"]);
    let mut loaded = Journal::load(&paths).unwrap().unwrap();
    update::roll_back(&paths, &mut loaded, &mut NoFaults).unwrap();
    assert_eq!(snapshot(&paths.dir), before);
    for at in 0..count.seen {
        let (paths, _, _) = prepared(&format!("update-no-libs-{at}"));
        fs::remove_dir_all(paths.dir.join("libs")).unwrap();
        let mut j = update::prepare(&paths, V2).unwrap();
        assert!(update::replace(&paths, &mut j, &mut stop_at(Some(at))).is_err());
        recover(&paths);
        assert_eq!(snapshot(&paths.dir), before, "after a stop at {}", count.names[at]);
        assert_update_dir_clean(&paths);
    }
}

/// The window process folder `ui\` (hundreds of files in nested folders) is one element of the plan: it
/// moves whole, so no file of the old window process stays beside the new ones, and a roll-back brings the old tree
/// back exactly, also after a stop at any point.
#[test]
fn window_process_folder_is_replaced_and_rolled_back_whole() {
    fn folder(test: &str) -> Paths {
        let paths = Paths::new(temp_dir(test).join("WritePilot"));
        let d = &paths.dir;
        fs::create_dir_all(d.join("ui/Microsoft.UI.Xaml/Assets")).unwrap();
        fs::write(d.join("writepilot.exe"), "exe v1").unwrap();
        fs::write(d.join("ui/WritePilot.UI.exe"), "ui v1").unwrap();
        fs::write(d.join("ui/Microsoft.UI.Xaml/Assets/NoiseAsset_256x256.png"), "png v1").unwrap();
        fs::write(d.join("ui/only-in-v1.dll"), "old").unwrap();
        let pkg = paths.package();
        fs::create_dir_all(pkg.join("ui/Microsoft.UI.Xaml/Assets")).unwrap();
        fs::create_dir_all(pkg.join("ui/en-us")).unwrap();
        fs::write(pkg.join("writepilot.exe"), "exe v2").unwrap();
        fs::write(pkg.join("ui/WritePilot.UI.exe"), "ui v2").unwrap();
        fs::write(pkg.join("ui/Microsoft.UI.Xaml/Assets/NoiseAsset_256x256.png"), "png v2").unwrap();
        for i in 0..300 {
            fs::write(pkg.join(format!("ui/lib{i}.dll")), format!("dll {i}")).unwrap();
        }
        fs::write(pkg.join("ui/en-us/Microsoft.ui.xaml.dll.mui"), "mui v2").unwrap();
        paths
    }
    let paths = folder("update-ui");
    let before = snapshot(&paths.dir);
    let mut j = update::prepare(&paths, V2).unwrap();
    assert_eq!(j.items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["ui", "writepilot.exe"]);
    let mut count = stop_at(None);
    update::replace(&paths, &mut j, &mut count).unwrap();
    let after = snapshot(&paths.dir);
    assert_eq!(after["ui/WritePilot.UI.exe"], b"ui v2");
    assert_eq!(after["ui/Microsoft.UI.Xaml/Assets/NoiseAsset_256x256.png"], b"png v2");
    assert_eq!(after["ui/en-us/Microsoft.ui.xaml.dll.mui"], b"mui v2");
    assert_eq!(after.keys().filter(|k| k.starts_with("ui/lib")).count(), 300);
    assert!(!after.contains_key("ui/only-in-v1.dll"));
    let mut loaded = Journal::load(&paths).unwrap().unwrap();
    update::roll_back(&paths, &mut loaded, &mut NoFaults).unwrap();
    assert_eq!(snapshot(&paths.dir), before);
    for at in 0..count.seen {
        let paths = folder(&format!("update-ui-{at}"));
        let mut j = update::prepare(&paths, V2).unwrap();
        assert!(update::replace(&paths, &mut j, &mut stop_at(Some(at))).is_err());
        recover(&paths);
        assert_eq!(snapshot(&paths.dir), before, "after a stop at {}", count.names[at]);
        assert_update_dir_clean(&paths);
    }
}

/// Fonts the user put in `fonts\` survive the update: a file in its root and a folder of the user's stay, the package's
/// own file and subfolder replace theirs (the subfolder whole), and a roll-back brings the old `fonts\` back exactly,
/// also after a stop at any point.
#[test]
fn user_fonts_stay_and_package_fonts_are_replaced() {
    fn folder(test: &str) -> Paths {
        let paths = Paths::new(temp_dir(test).join("WritePilot"));
        let d = &paths.dir;
        fs::create_dir_all(d.join("fonts/mine")).unwrap();
        fs::create_dir_all(d.join("fonts/Pack")).unwrap();
        fs::write(d.join("writepilot.exe"), "exe v1").unwrap();
        fs::write(d.join("fonts/Inter.ttf"), "font v1").unwrap();
        fs::write(d.join("fonts/My Font.ttf"), "the user's font").unwrap();
        fs::write(d.join("fonts/mine/Other.otf"), "the user's folder").unwrap();
        fs::write(d.join("fonts/Pack/Regular.otf"), "pack v1").unwrap();
        fs::write(d.join("fonts/Pack/only-in-v1.otf"), "old").unwrap();
        let pkg = paths.package();
        fs::create_dir_all(pkg.join("fonts/Pack")).unwrap();
        fs::write(pkg.join("writepilot.exe"), "exe v2").unwrap();
        fs::write(pkg.join("fonts/Inter.ttf"), "font v2").unwrap();
        fs::write(pkg.join("fonts/Pack/Regular.otf"), "pack v2").unwrap();
        paths
    }
    let paths = folder("update-fonts");
    let before = snapshot(&paths.dir);
    let mut j = update::prepare(&paths, V2).unwrap();
    assert_eq!(j.items.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["fonts/Inter.ttf", "fonts/Pack", "writepilot.exe"]);
    let mut count = stop_at(None);
    update::replace(&paths, &mut j, &mut count).unwrap();
    let after = snapshot(&paths.dir);
    assert_eq!(after["fonts/Inter.ttf"], b"font v2");
    assert_eq!(after["fonts/My Font.ttf"], b"the user's font");
    assert_eq!(after["fonts/mine/Other.otf"], b"the user's folder");
    assert_eq!(after["fonts/Pack/Regular.otf"], b"pack v2");
    assert!(!after.contains_key("fonts/Pack/only-in-v1.otf"));
    let mut loaded = Journal::load(&paths).unwrap().unwrap();
    update::roll_back(&paths, &mut loaded, &mut NoFaults).unwrap();
    assert_eq!(snapshot(&paths.dir), before);
    for at in 0..count.seen {
        let paths = folder(&format!("update-fonts-{at}"));
        let mut j = update::prepare(&paths, V2).unwrap();
        assert!(update::replace(&paths, &mut j, &mut stop_at(Some(at))).is_err());
        recover(&paths);
        assert_eq!(snapshot(&paths.dir), before, "after a stop at {}", count.names[at]);
        assert_update_dir_clean(&paths);
    }
}
