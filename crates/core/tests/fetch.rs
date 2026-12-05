//! Getting the engine's files: what is needed on which machine, nothing fetched when all is in place, only the missing
//! file fetched, a repeat after a broken connection, cancel during the pause between attempts, no repeats for 404 and
//! for a damaged download. Against a small HTTP server on std::net::TcpListener, through the real ureq transport.

mod common;

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use common::{entry, sha256_hex, stored_zip, temp_dir};
use writepilot_core::bundle;
use writepilot_core::catalog::{BundleKind, model};
use writepilot_core::download::{DownloadError, HttpTransport, RangeRequest, Response, Transport, TransportError};
use writepilot_core::fetch::{FetchError, FetchEvent, Item, ItemKind, Layout, Retry, fetch, missing, needed_bundles, plan};
use writepilot_core::hardware::{Cpu, Gpu, GpuKind, GpuVendor, Hardware, Memory, Power};

// ---------------------------------------------------------------- test server

/// What the server does with a request: `(status, body, cut)`; `cut` closes the connection after that many bytes.
type Handler = dyn Fn(&str, Option<u64>, usize) -> (u16, Vec<u8>, Option<usize>) + Send + Sync;
/// (path, range start) of every request.
type RequestLog = Arc<Mutex<Vec<(String, Option<u64>)>>>;

struct Server {
    base: String,
    log: RequestLog,
}

impl Server {
    fn start(handler: Box<Handler>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let log = Arc::new(Mutex::new(Vec::new()));
        let log2 = log.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let Some((path, range)) = read_request(&stream) else { continue };
                let index = {
                    let mut l = log2.lock().unwrap();
                    l.push((path.clone(), range));
                    l.len() - 1
                };
                let (status, body, cut) = handler(&path, range, index);
                reply(stream, status, &body, range, cut);
            }
        });
        Server { base, log }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn requests(&self) -> Vec<(String, Option<u64>)> {
        self.log.lock().unwrap().clone()
    }
}

fn read_request(stream: &TcpStream) -> Option<(String, Option<u64>)> {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).ok()?;
    let path = first.split_whitespace().nth(1)?.to_owned();
    let mut range = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 || line == "\r\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("range")
        {
            range = v.trim().strip_prefix("bytes=").and_then(|r| r.strip_suffix('-')).and_then(|s| s.parse().ok());
        }
    }
    Some((path, range))
}

/// A 200 with the whole body, a 206 from `range` for a successful status with a range, an error status as is.
fn reply(mut stream: TcpStream, status: u16, body: &[u8], range: Option<u64>, cut: Option<usize>) {
    let total = body.len();
    let (status, part, extra) = match (status, range) {
        (200, Some(start)) if (start as usize) < total => {
            let s = start as usize;
            (206, &body[s..], format!("Content-Range: bytes {s}-{}/{total}\r\n", total - 1))
        }
        (200, _) => (200, body, String::new()),
        (other, _) => (other, &body[..0], String::new()),
    };
    let head = format!("HTTP/1.1 {status} X\r\nConnection: close\r\nETag: \"v1\"\r\nContent-Length: {}\r\n{extra}\r\n", part.len());
    if stream.write_all(head.as_bytes()).is_err() {
        return;
    }
    let n = cut.unwrap_or(part.len()).min(part.len());
    let _ = stream.write_all(&part[..n]);
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
}

// ---------------------------------------------------------------- files

fn pseudo_random(n: usize, seed: u32) -> Vec<u8> {
    let mut x = seed.wrapping_mul(2_654_435_761).max(1);
    (0..n)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

struct Files {
    archive: Vec<u8>,
    model: Vec<u8>,
}

fn files() -> Files {
    Files {
        archive: stored_zip(&[entry("llama.dll", b"llama"), entry("ggml-base.dll", &pseudo_random(3000, 3))]),
        model: pseudo_random(300_000, 7),
    }
}

fn bundle_item(server: &Server, dir: &Path, name: &str, data: &[u8]) -> Item {
    Item {
        name: name.into(),
        url: server.url(&format!("/{name}.zip")),
        size: data.len() as u64,
        sha256: sha256_hex(data),
        kind: ItemKind::Bundle { archive: dir.join("_archives").join(format!("{name}.zip")), dir: dir.join(name) },
    }
}

fn model_item(server: &Server, dir: &Path, data: &[u8]) -> Item {
    Item {
        name: "test-model".into(),
        url: server.url("/model.gguf"),
        size: data.len() as u64,
        sha256: sha256_hex(data),
        kind: ItemKind::Model { path: dir.join("models").join("model.gguf") },
    }
}

fn serve_files(f: &Files) -> Server {
    let (archive, model) = (f.archive.clone(), f.model.clone());
    Server::start(Box::new(move |path, _, _| match path {
        "/cpu.zip" | "/vulkan.zip" => (200, archive.clone(), None),
        "/model.gguf" => (200, model.clone(), None),
        _ => (404, Vec::new(), None),
    }))
}

fn quick_retry() -> Retry {
    Retry { attempts: 4, first_pause: Duration::from_millis(20), factor: 2, max_pause: Duration::from_millis(200) }
}

fn run(items: &[Item], retry: &Retry) -> (Result<(), FetchError>, Vec<FetchEvent>) {
    let mut events = Vec::new();
    let r = fetch(items, &HttpTransport::new(), &AtomicBool::new(false), retry, &mut |e| events.push(e));
    (r, events)
}

// ---------------------------------------------------------------- tests

#[test]
fn everything_in_place_uses_no_network() {
    let f = files();
    let server = serve_files(&f);
    let dir = temp_dir("fetch-in-place");
    let items = [bundle_item(&server, &dir, "cpu", &f.archive), model_item(&server, &dir, &f.model)];
    // First run: everything is fetched, the bundle unpacked (archive deleted), the model stamped.
    let (r, events) = run(&items, &quick_retry());
    r.unwrap();
    assert_eq!(server.requests().len(), 2);
    assert!(bundle::is_extracted(&dir.join("cpu"), &items[0].sha256));
    assert!(!dir.join("_archives").join("cpu.zip").exists(), "the archive is deleted after unpacking");
    assert_eq!(fs::read(dir.join("models").join("model.gguf")).unwrap(), f.model);
    assert!(missing(&items).is_empty());
    let total = (f.archive.len() + f.model.len()) as u64;
    match events.iter().rev().find(|e| matches!(e, FetchEvent::Progress { .. })) {
        Some(FetchEvent::Progress { all_received, all_total, .. }) => assert_eq!((*all_received, *all_total), (total, total)),
        e => panic!("{e:?}"),
    }
    let ready: Vec<&str> = events.iter().filter_map(|e| if let FetchEvent::Ready { item } = e { Some(item.as_str()) } else { None }).collect();
    assert_eq!(ready, ["cpu", "test-model"]);

    // Second run: nothing to do, no request.
    let (r, events) = run(&items, &quick_retry());
    r.unwrap();
    assert!(events.is_empty(), "{events:?}");
    assert_eq!(server.requests().len(), 2);

    // A correct model without its stamp (copied in by hand) is hashed, not downloaded.
    fs::remove_file(writepilot_core::fetch::stamp_path(&dir.join("models").join("model.gguf"))).unwrap();
    assert_eq!(missing(&items).len(), 1);
    let (r, _) = run(&items, &quick_retry());
    r.unwrap();
    assert_eq!(server.requests().len(), 2, "no network for a correct file");
    assert!(missing(&items).is_empty());
}

#[test]
fn only_the_missing_file_is_fetched() {
    let f = files();
    let server = serve_files(&f);
    let dir = temp_dir("fetch-one-missing");
    let items = [bundle_item(&server, &dir, "cpu", &f.archive), bundle_item(&server, &dir, "vulkan", &f.archive), model_item(&server, &dir, &f.model)];
    run(&items, &quick_retry()).0.unwrap();
    assert_eq!(server.requests().len(), 3);
    fs::remove_dir_all(dir.join("vulkan")).unwrap();
    let left = missing(&items);
    assert_eq!(left.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["vulkan"]);
    let (r, events) = run(&items, &quick_retry());
    r.unwrap();
    assert_eq!(server.requests()[3..].iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(), ["/vulkan.zip"]);
    // Totals count only what was missing.
    assert!(events.iter().all(|e| !matches!(e, FetchEvent::Progress { all_total, .. } if *all_total != f.archive.len() as u64)));
    assert!(bundle::is_extracted(&dir.join("vulkan"), &items[1].sha256));
}

#[test]
fn broken_connection_is_repeated_and_resumes() {
    let model = pseudo_random(400_000, 11);
    let data = model.clone();
    // The first two answers break off: after 100 000 bytes, then 50 000 bytes later.
    let server = Server::start(Box::new(move |_, _, index| match index {
        0 => (200, data.clone(), Some(100_000)),
        1 => (200, data.clone(), Some(50_000)),
        _ => (200, data.clone(), None),
    }));
    let dir = temp_dir("fetch-resume");
    let items = [model_item(&server, &dir, &model)];
    let (r, events) = run(&items, &quick_retry());
    r.unwrap();
    assert_eq!(fs::read(dir.join("models").join("model.gguf")).unwrap(), model);
    assert_eq!(server.requests().iter().map(|(_, r)| *r).collect::<Vec<_>>(), [None, Some(100_000), Some(150_000)]);
    let retries: Vec<(u32, u64)> = events
        .iter()
        .filter_map(|e| if let FetchEvent::Retrying { attempt, pause_ms, .. } = e { Some((*attempt, *pause_ms)) } else { None })
        .collect();
    assert_eq!(retries, [(1, 20), (2, 40)], "growing pauses");

    // Out of attempts: the last error is reported with the number of attempts.
    let data = model.clone();
    let server = Server::start(Box::new(move |_, _, _| (200, data.clone(), Some(10))));
    let dir = temp_dir("fetch-give-up");
    let items = [model_item(&server, &dir, &model)];
    let (r, _) = run(&items, &quick_retry());
    assert!(matches!(r, Err(FetchError::Download { attempts: 4, error: DownloadError::Interrupted { .. }, .. })), "{r:?}");
    assert_eq!(server.requests().len(), 4);
}

#[test]
fn cancel_during_the_pause_between_attempts() {
    let server = Server::start(Box::new(|_, _, _| (503, Vec::new(), None)));
    let dir = temp_dir("fetch-cancel-pause");
    let items = [model_item(&server, &dir, b"model bytes")];
    let cancel = Arc::new(AtomicBool::new(false));
    let retry = Retry { attempts: 5, first_pause: Duration::from_secs(30), factor: 2, max_pause: Duration::from_secs(60) };
    let started = Instant::now();
    let flag = cancel.clone();
    let canceller = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        flag.store(true, Ordering::Relaxed);
    });
    let mut events = Vec::new();
    let r = fetch(&items, &HttpTransport::new(), &cancel, &retry, &mut |e| events.push(e));
    canceller.join().unwrap();
    assert!(matches!(r, Err(FetchError::Cancelled)), "{r:?}");
    assert!(started.elapsed() < Duration::from_secs(5), "cancel waited out the pause: {:?}", started.elapsed());
    assert_eq!(server.requests().len(), 1);
    assert!(matches!(events.as_slice(), [FetchEvent::Retrying { attempt: 1, pause_ms: 30_000, .. }]), "{events:?}");
}

#[test]
fn not_found_and_damaged_files_are_not_repeated() {
    let server = Server::start(Box::new(|_, _, _| (404, Vec::new(), None)));
    let dir = temp_dir("fetch-404");
    let items = [model_item(&server, &dir, b"model bytes")];
    let (r, events) = run(&items, &quick_retry());
    assert!(matches!(r, Err(FetchError::Download { attempts: 1, error: DownloadError::Http { status: 404 }, .. })), "{r:?}");
    assert_eq!(server.requests().len(), 1);
    assert!(!events.iter().any(|e| matches!(e, FetchEvent::Retrying { .. })));

    // The server sends other bytes of the right length: checksum mismatch, also not repeated.
    let server = Server::start(Box::new(|_, _, _| (200, b"MODEL BYTES".to_vec(), None)));
    let dir = temp_dir("fetch-bad-sum");
    let items = [model_item(&server, &dir, b"model bytes")];
    let (r, _) = run(&items, &quick_retry());
    assert!(matches!(r, Err(FetchError::Download { attempts: 1, error: DownloadError::ChecksumMismatch { .. }, .. })), "{r:?}");
    assert_eq!(server.requests().len(), 1);
    assert!(!dir.join("models").join("model.gguf").exists());
}

#[test]
fn damaged_bundle_archive_is_not_left_ready() {
    // The archive matches its sha256 (the server sent what the catalog lists) but is not a zip.
    let bogus = b"not a zip archive at all".to_vec();
    let data = bogus.clone();
    let server = Server::start(Box::new(move |_, _, _| (200, data.clone(), None)));
    let dir = temp_dir("fetch-bad-zip");
    let items = [bundle_item(&server, &dir, "cpu", &bogus)];
    let (r, _) = run(&items, &quick_retry());
    assert!(matches!(r, Err(FetchError::Unpack { .. })), "{r:?}");
    assert!(!dir.join("cpu").exists());
    assert_eq!(missing(&items).len(), 1);
}

// ---------------------------------------------------------------- what is needed

fn machine(gpus: Vec<Gpu>) -> Hardware {
    Hardware {
        cpu: Cpu { name: "cpu".into(), physical_cores: 8, performance_cores: None, logical_processors: 16 },
        memory: Memory { total_bytes: 32 << 30, available_bytes: 16 << 30 },
        gpus,
        power: Power::Ac,
    }
}

fn gpu(name: &str, vendor: GpuVendor, kind: GpuKind) -> Gpu {
    Gpu { name: name.into(), vendor, kind, dedicated_memory_bytes: 8 << 30, shared_memory_bytes: 16 << 30, driver_version: "1.2.3.4".into(), luid: None, dedicated_used_bytes: None }
}

/// Records requests and answers 404, so nothing real is downloaded.
struct Recorder(Mutex<Vec<String>>);

impl Transport for Recorder {
    fn get(&self, url: &str, _range: Option<&RangeRequest>) -> Result<Response, TransportError> {
        self.0.lock().unwrap().push(url.to_string());
        Ok(Response { status: 404, content_length: None, content_range: None, validator: None, body: Box::new(std::io::empty()) })
    }
}

#[test]
fn cuda_only_on_a_machine_with_nvidia() {
    let amd = machine(vec![gpu("Radeon RX 7600", GpuVendor::Amd, GpuKind::Discrete)]);
    let intel_igpu = machine(vec![gpu("Intel(R) Graphics", GpuVendor::Intel, GpuKind::Integrated)]);
    let nvidia_laptop_igpu_only = machine(vec![gpu("NVIDIA GeForce MX", GpuVendor::Nvidia, GpuKind::Integrated)]);
    let rtx = machine(vec![
        gpu("Intel(R) Graphics", GpuVendor::Intel, GpuKind::Integrated),
        gpu("NVIDIA GeForce RTX 4070", GpuVendor::Nvidia, GpuKind::Discrete),
    ]);
    for hw in [&amd, &intel_igpu, &nvidia_laptop_igpu_only, &machine(vec![])] {
        assert_eq!(needed_bundles(hw), [BundleKind::Cpu, BundleKind::Vulkan], "{:?}", hw.gpus);
    }
    assert_eq!(needed_bundles(&rtx), [BundleKind::Cpu, BundleKind::Vulkan, BundleKind::Cuda, BundleKind::Cudart]);

    let dir = temp_dir("fetch-no-nvidia");
    let layout = Layout { libs: dir.join("llama"), models: dir.join("models") };
    let e2b = model("gemma-4-e2b").unwrap();
    // The processor and Vulkan bundles came with the application.
    for b in [BundleKind::Cpu, BundleKind::Vulkan] {
        let bundle = writepilot_core::catalog::library_bundle(b);
        let d = layout.bundle_dir(bundle);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join(bundle::MARKER), bundle.sha256).unwrap();
    }
    let items = plan(&layout, &amd, e2b);
    assert_eq!(items.len(), 3);
    assert_eq!(missing(&items).iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["gemma-4-e2b"]);
    let rec = Recorder(Mutex::new(Vec::new()));
    let r = fetch(&items, &rec, &AtomicBool::new(false), &quick_retry(), &mut |_| {});
    assert!(matches!(r, Err(FetchError::Download { .. })));
    assert_eq!(*rec.0.lock().unwrap(), [e2b.url()], "only the model was asked for, no CUDA");

    // A machine with an NVIDIA card needs CUDA and its runtime, which do not come with the application.
    let items = plan(&layout, &rtx, e2b);
    let names: Vec<String> = missing(&items).iter().map(|i| i.name.clone()).collect();
    assert_eq!(names, ["llama-b12110-bin-win-cuda-13.4-x64.zip", "cudart-llama-bin-win-cuda-13.4-x64.zip", "gemma-4-e2b"]);
    let need: u64 = missing(&items).iter().map(|i| i.size).sum();
    assert_eq!(need, 169_175_655 + 423_535_356 + 2_841_481_184);
    let paths: HashMap<String, PathBuf> = items
        .iter()
        .map(|i| (i.name.clone(), match &i.kind { ItemKind::Bundle { dir, .. } => dir.clone(), ItemKind::Model { path } => path.clone() }))
        .collect();
    assert_eq!(paths["llama-b12110-bin-win-cuda-13.4-x64.zip"], dir.join("llama").join("cuda-13.4"));
    assert_eq!(paths["gemma-4-e2b"], dir.join("models").join("gemma-4-E2B-it-Q4_0.gguf"));
}
