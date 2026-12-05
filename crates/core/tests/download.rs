//! Downloader against a small HTTP server on std::net::TcpListener, through the real ureq transport.

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use sha2::{Digest, Sha256};
use writepilot_core::download::{DownloadError, HttpTransport, Outcome, Target, download, part_path, state_path};

// ---------------------------------------------------------------- test server

#[derive(Debug, Clone)]
struct Request {
    path: String,
    range: Option<String>,
    if_range: Option<String>,
}

enum Reply {
    /// `body` is sent after the head; `cut` closes the connection after that many body bytes.
    Data { status: u16, headers: Vec<(String, String)>, body: Vec<u8>, cut: Option<usize> },
    Redirect(String),
}

struct Server {
    base: String,
    requests: Arc<Mutex<Vec<Request>>>,
    /// Body bytes actually written per request.
    sent: Arc<Mutex<Vec<usize>>>,
}

impl Server {
    fn start(handler: impl Fn(&Request, usize) -> Reply + Send + 'static) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let (log, sent_log) = (requests.clone(), sent.clone());
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let Some(req) = read_request(&stream) else { continue };
                let index = {
                    let mut log = log.lock().unwrap();
                    log.push(req.clone());
                    log.len() - 1
                };
                let written = write_reply(stream, handler(&req, index));
                sent_log.lock().unwrap().push(written);
            }
        });
        Server { base, requests, sent }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    fn sent(&self) -> Vec<usize> {
        self.sent.lock().unwrap().clone()
    }
}

fn read_request(stream: &TcpStream) -> Option<Request> {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).ok()?;
    let path = first.split_whitespace().nth(1)?.to_owned();
    let mut req = Request { path, range: None, if_range: None };
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 || line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let value = value.trim().to_owned();
            match name.trim().to_ascii_lowercase().as_str() {
                "range" => req.range = Some(value),
                "if-range" => req.if_range = Some(value),
                _ => {}
            }
        }
    }
    Some(req)
}

fn write_reply(mut stream: TcpStream, reply: Reply) -> usize {
    let (status, headers, body, cut) = match reply {
        Reply::Data { status, headers, body, cut } => (status, headers, body, cut),
        Reply::Redirect(location) => (302, vec![("Location".into(), location), ("Content-Length".into(), "0".into())], vec![], None),
    };
    let mut head = format!("HTTP/1.1 {status} X\r\nConnection: close\r\n");
    for (k, v) in &headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    if stream.write_all(head.as_bytes()).is_err() {
        return 0;
    }
    let n = cut.unwrap_or(body.len()).min(body.len());
    // The client may hang up early (cancel); count what went out.
    let mut written = 0;
    for chunk in body[..n].chunks(16 << 10) {
        if stream.write_all(chunk).is_err() {
            break;
        }
        written += chunk.len();
    }
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Both);
    written
}

/// The file as a range-aware server sends it. `honor_range: false` = a server that ignores Range.
/// `If-Range` with another marker gets the whole file, as RFC 9110 says.
fn file_reply(data: &[u8], etag: &str, req: &Request, honor_range: bool) -> Reply {
    let start = req
        .range
        .as_deref()
        .and_then(|r| r.strip_prefix("bytes="))
        .and_then(|r| r.strip_suffix('-'))
        .and_then(|s| s.parse::<usize>().ok());
    let if_range_ok = req.if_range.as_deref().is_none_or(|v| v == etag);
    match start {
        Some(start) if honor_range && if_range_ok && start < data.len() => Reply::Data {
            status: 206,
            headers: vec![
                ("ETag".into(), etag.into()),
                ("Content-Length".into(), (data.len() - start).to_string()),
                ("Content-Range".into(), format!("bytes {}-{}/{}", start, data.len() - 1, data.len())),
            ],
            body: data[start..].to_vec(),
            cut: None,
        },
        _ => full(data, etag, None),
    }
}

fn full(data: &[u8], etag: &str, cut: Option<usize>) -> Reply {
    Reply::Data {
        status: 200,
        headers: vec![("ETag".into(), etag.into()), ("Content-Length".into(), data.len().to_string())],
        body: data.to_vec(),
        cut,
    }
}

// ---------------------------------------------------------------- helpers

const SIZE: usize = 300_000;

fn data(seed: u32) -> Vec<u8> {
    let mut x = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
    (0..SIZE)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 24) as u8
        })
        .collect()
}

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("wp-core-dl-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }
    fn file(&self) -> PathBuf {
        self.0.join("model.gguf")
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Run {
    result: Result<Outcome, DownloadError>,
    progress: Vec<(u64, u64)>,
}

fn run(url: &str, path: &Path, content: &[u8]) -> Run {
    run_with(url, path, content.len() as u64, &sha(content), None)
}

/// `cancel_at`: set the cancel flag from the progress callback once this many bytes arrived.
fn run_with(url: &str, path: &Path, size: u64, sha256: &str, cancel_at: Option<u64>) -> Run {
    let cancel = AtomicBool::new(false);
    let mut progress = Vec::new();
    let target = Target { url, path, size, sha256 };
    let result = download(&HttpTransport::new(), &target, &cancel, &mut |got, total| {
        progress.push((got, total));
        if cancel_at.is_some_and(|at| got >= at) {
            cancel.store(true, Ordering::Relaxed);
        }
    });
    Run { result, progress }
}

fn assert_clean(path: &Path) {
    assert!(!part_path(path).exists(), "part left behind");
    assert!(!state_path(path).exists(), "state left behind");
}

fn range_start(req: &Request) -> Option<u64> {
    req.range.as_deref()?.strip_prefix("bytes=")?.strip_suffix('-')?.parse().ok()
}

// ---------------------------------------------------------------- tests

#[test]
fn plain_download_with_progress() {
    let content = data(1);
    let c = content.clone();
    let server = Server::start(move |req, _| file_reply(&c, "\"v1\"", req, true));
    let dir = Dir::new("plain");
    let r = run(&server.url("/m"), &dir.file(), &content);
    assert!(matches!(r.result, Ok(Outcome::Downloaded)), "{:?}", r.result);
    assert_eq!(std::fs::read(dir.file()).unwrap(), content);
    assert_clean(&dir.file());
    assert_eq!(r.progress.first(), Some(&(0, 300_000)));
    assert_eq!(r.progress.last(), Some(&(300_000, 300_000)));
    assert!(r.progress.windows(2).all(|w| w[0].0 <= w[1].0));
    assert_eq!(server.requests().len(), 1);
    assert_eq!(server.requests()[0].range, None);
}

#[test]
fn broken_connection_then_resume_asks_only_for_the_rest() {
    let content = data(2);
    let c = content.clone();
    let server = Server::start(move |req, i| if i == 0 { full(&c, "\"v1\"", Some(120_000)) } else { file_reply(&c, "\"v1\"", req, true) });
    let dir = Dir::new("resume");
    let r = run(&server.url("/m"), &dir.file(), &content);
    let Err(DownloadError::Interrupted { received, .. }) = r.result else { panic!("{:?}", r.result) };
    assert!(received > 0 && received <= 120_000, "received {received}");
    assert!(!dir.file().exists());
    assert_eq!(std::fs::metadata(part_path(&dir.file())).unwrap().len(), received);

    let r = run(&server.url("/m"), &dir.file(), &content);
    assert!(matches!(r.result, Ok(Outcome::Downloaded)), "{:?}", r.result);
    let reqs = server.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(range_start(&reqs[1]), Some(received));
    assert_eq!(reqs[1].if_range.as_deref(), Some("\"v1\""));
    assert_eq!(server.sent()[1], SIZE - received as usize);
    assert_eq!(r.progress.first(), Some(&(received, 300_000)));
    assert_eq!(std::fs::read(dir.file()).unwrap(), content);
    assert_clean(&dir.file());
}

#[test]
fn server_ignores_range_and_sends_everything() {
    let content = data(3);
    let c = content.clone();
    let server = Server::start(move |req, i| if i == 0 { full(&c, "\"v1\"", Some(100_000)) } else { file_reply(&c, "\"v1\"", req, false) });
    let dir = Dir::new("norange");
    assert!(matches!(run(&server.url("/m"), &dir.file(), &content).result, Err(DownloadError::Interrupted { .. })));
    let r = run(&server.url("/m"), &dir.file(), &content);
    assert!(matches!(r.result, Ok(Outcome::Downloaded)), "{:?}", r.result);
    let reqs = server.requests();
    assert!(range_start(&reqs[1]).is_some());
    assert_eq!(server.sent()[1], SIZE);
    assert_eq!(std::fs::read(dir.file()).unwrap(), content);
    assert_clean(&dir.file());
}

#[test]
fn file_changed_on_server_with_if_range() {
    // First attempt got part of an old version; the server now has a new one and answers If-Range with all of it.
    let (old, new) = (data(4), data(5));
    let (o, n) = (old.clone(), new.clone());
    let server = Server::start(move |req, i| if i == 0 { full(&o, "\"old\"", Some(150_000)) } else { file_reply(&n, "\"new\"", req, true) });
    let dir = Dir::new("changed-ifrange");
    let r = run(&server.url("/m"), &dir.file(), &new);
    assert!(matches!(r.result, Err(DownloadError::Interrupted { .. })), "{:?}", r.result);
    let r = run(&server.url("/m"), &dir.file(), &new);
    assert!(matches!(r.result, Ok(Outcome::Downloaded)), "{:?}", r.result);
    let reqs = server.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[1].if_range.as_deref(), Some("\"old\""));
    assert_eq!(server.sent()[1], SIZE);
    assert_eq!(std::fs::read(dir.file()).unwrap(), new);
}

#[test]
fn file_changed_on_server_without_if_range_support() {
    // The server ignores If-Range and answers the range from the new file with a new ETag: the downloader must
    // notice the marker change and start over instead of gluing two versions together.
    let (old, new) = (data(6), data(7));
    let (o, n) = (old.clone(), new.clone());
    let server = Server::start(move |req, i| {
        if i == 0 {
            return full(&o, "\"old\"", Some(150_000));
        }
        let mut plain = req.clone();
        plain.if_range = None;
        file_reply(&n, "\"new\"", &plain, true)
    });
    let dir = Dir::new("changed-noifrange");
    assert!(matches!(run(&server.url("/m"), &dir.file(), &new).result, Err(DownloadError::Interrupted { .. })));
    let r = run(&server.url("/m"), &dir.file(), &new);
    assert!(matches!(r.result, Ok(Outcome::Downloaded)), "{:?}", r.result);
    let reqs = server.requests();
    assert_eq!(reqs.len(), 3, "{reqs:?}");
    assert!(range_start(&reqs[1]).is_some());
    assert_eq!(reqs[2].range, None);
    assert_eq!(std::fs::read(dir.file()).unwrap(), new);
    assert_clean(&dir.file());
}

#[test]
fn damaged_bytes_fail_the_checksum_and_the_next_attempt_starts_clean() {
    let content = data(8);
    let mut damaged = content.clone();
    damaged[200_000] ^= 0x40;
    let (c, d) = (content.clone(), damaged.clone());
    let server = Server::start(move |req, i| if i == 0 { file_reply(&d, "\"v1\"", req, true) } else { file_reply(&c, "\"v1\"", req, true) });
    let dir = Dir::new("checksum");
    let r = run(&server.url("/m"), &dir.file(), &content);
    let Err(DownloadError::ChecksumMismatch { expected, actual }) = r.result else { panic!("{:?}", r.result) };
    assert_eq!(expected, sha(&content));
    assert_eq!(actual, sha(&damaged));
    assert!(!dir.file().exists());
    assert_clean(&dir.file());

    let r = run(&server.url("/m"), &dir.file(), &content);
    assert!(matches!(r.result, Ok(Outcome::Downloaded)), "{:?}", r.result);
    assert_eq!(server.requests()[1].range, None);
    assert_eq!(std::fs::read(dir.file()).unwrap(), content);
}

#[test]
fn cancel_in_the_middle_then_continue() {
    let content = data(9);
    let c = content.clone();
    let server = Server::start(move |req, _| file_reply(&c, "\"v1\"", req, true));
    let dir = Dir::new("cancel");
    let r = run_with(&server.url("/m"), &dir.file(), SIZE as u64, &sha(&content), Some(100_000));
    let Err(DownloadError::Cancelled { received }) = r.result else { panic!("{:?}", r.result) };
    assert!((100_000..SIZE as u64).contains(&received), "received {received}");
    assert_eq!(std::fs::metadata(part_path(&dir.file())).unwrap().len(), received);
    assert!(state_path(&dir.file()).exists());

    let r = run(&server.url("/m"), &dir.file(), &content);
    assert!(matches!(r.result, Ok(Outcome::Downloaded)), "{:?}", r.result);
    assert_eq!(range_start(&server.requests()[1]), Some(received));
    assert_eq!(std::fs::read(dir.file()).unwrap(), content);
}

#[test]
fn cancel_before_start_does_not_touch_the_network() {
    let server = Server::start(|_, _| full(&[], "\"x\"", None));
    let dir = Dir::new("cancel-early");
    let cancel = AtomicBool::new(true);
    let url = server.url("/m");
    let target = Target { url: &url, path: &dir.file(), size: 10, sha256: &sha(b"0123456789") };
    let r = download(&HttpTransport::new(), &target, &cancel, &mut |_, _| {});
    assert!(matches!(r, Err(DownloadError::Cancelled { received: 0 })), "{r:?}");
    assert!(server.requests().is_empty());
}

#[test]
fn not_found_and_server_errors() {
    let content = data(10);
    let c = content.clone();
    let server = Server::start(move |req, i| match i {
        0 => Reply::Data { status: 404, headers: vec![("Content-Length".into(), "0".into())], body: vec![], cut: None },
        1 => full(&c, "\"v1\"", Some(50_000)),
        2 => Reply::Data { status: 503, headers: vec![("Content-Length".into(), "4".into())], body: b"busy".to_vec(), cut: None },
        _ => file_reply(&c, "\"v1\"", req, true),
    });
    let dir = Dir::new("status");
    let r = run(&server.url("/m"), &dir.file(), &content);
    assert!(matches!(r.result, Err(DownloadError::Http { status: 404 })), "{:?}", r.result);
    assert!(!dir.file().exists());
    assert_clean(&dir.file());

    let Err(DownloadError::Interrupted { received, .. }) = run(&server.url("/m"), &dir.file(), &content).result else {
        panic!("expected an interruption")
    };
    // A 5xx while resuming keeps the part.
    let r = run(&server.url("/m"), &dir.file(), &content);
    assert!(matches!(r.result, Err(DownloadError::Http { status: 503 })), "{:?}", r.result);
    assert_eq!(std::fs::metadata(part_path(&dir.file())).unwrap().len(), received);
    let r = run(&server.url("/m"), &dir.file(), &content);
    assert!(matches!(r.result, Ok(Outcome::Downloaded)), "{:?}", r.result);
    assert_eq!(range_start(&server.requests()[3]), Some(received));
    assert_eq!(std::fs::read(dir.file()).unwrap(), content);
}

#[test]
fn size_differs_from_the_declared_one() {
    let content = data(11);
    let c = content.clone();
    let server = Server::start(move |req, _| file_reply(&c, "\"v1\"", req, true));
    let dir = Dir::new("size");
    // The catalog says 299 999 bytes, the server has 300 000.
    let r = run_with(&server.url("/m"), &dir.file(), SIZE as u64 - 1, &sha(&content[..SIZE - 1]), None);
    let Err(DownloadError::SizeMismatch { expected, actual }) = r.result else { panic!("{:?}", r.result) };
    assert_eq!((expected, actual), (299_999, 300_000));
    assert!(!dir.file().exists());
    assert_clean(&dir.file());
}

#[test]
fn body_longer_than_declared_size_without_content_length() {
    // A server without Content-Length (close-delimited body) sending more than the catalog size.
    let content = data(12);
    let c = content.clone();
    let server = Server::start(move |_, _| Reply::Data { status: 200, headers: vec![], body: c.clone(), cut: None });
    let dir = Dir::new("size-stream");
    let r = run_with(&server.url("/m"), &dir.file(), 200_000, &sha(&content[..200_000]), None);
    let Err(DownloadError::SizeMismatch { expected, actual }) = r.result else { panic!("{:?}", r.result) };
    assert_eq!(expected, 200_000);
    assert!(actual > 200_000);
    assert!(!dir.file().exists());
    assert_clean(&dir.file());
}

#[test]
fn redirect_to_cdn_including_resume() {
    let content = data(13);
    let c = content.clone();
    let server = Arc::new(Mutex::new(String::new()));
    let base = server.clone();
    let srv = Server::start(move |req, i| {
        if req.path == "/repo/resolve/main/model.gguf" {
            return Reply::Redirect(format!("{}/cdn/blob?sig=1", base.lock().unwrap()));
        }
        if i == 1 { full(&c, "\"cdn\"", Some(80_000)) } else { file_reply(&c, "\"cdn\"", req, true) }
    });
    *server.lock().unwrap() = srv.base.clone();
    let dir = Dir::new("redirect");
    let url = srv.url("/repo/resolve/main/model.gguf");
    let Err(DownloadError::Interrupted { received, .. }) = run(&url, &dir.file(), &content).result else {
        panic!("expected an interruption")
    };
    let r = run(&url, &dir.file(), &content);
    assert!(matches!(r.result, Ok(Outcome::Downloaded)), "{:?}", r.result);
    let reqs = srv.requests();
    let paths: Vec<&str> = reqs.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(paths, ["/repo/resolve/main/model.gguf", "/cdn/blob?sig=1", "/repo/resolve/main/model.gguf", "/cdn/blob?sig=1"]);
    // The range survives the redirect.
    assert_eq!(range_start(&reqs[3]), Some(received));
    assert_eq!(srv.sent()[3], SIZE - received as usize);
    assert_eq!(std::fs::read(dir.file()).unwrap(), content);
}

#[test]
fn file_in_place_is_not_downloaded_again() {
    let content = data(14);
    let c = content.clone();
    let server = Server::start(move |req, _| file_reply(&c, "\"v1\"", req, true));
    let dir = Dir::new("present");
    assert!(matches!(run(&server.url("/m"), &dir.file(), &content).result, Ok(Outcome::Downloaded)));
    let r = run(&server.url("/m"), &dir.file(), &content);
    assert!(matches!(r.result, Ok(Outcome::AlreadyPresent)), "{:?}", r.result);
    assert_eq!(r.progress, [(300_000, 300_000)]);
    assert_eq!(server.requests().len(), 1);

    // A wrong file under the final name is replaced.
    let mut wrong = content.clone();
    wrong[5] ^= 1;
    std::fs::write(dir.file(), &wrong).unwrap();
    let r = run(&server.url("/m"), &dir.file(), &content);
    assert!(matches!(r.result, Ok(Outcome::Downloaded)), "{:?}", r.result);
    assert_eq!(server.requests().len(), 2);
    assert_eq!(std::fs::read(dir.file()).unwrap(), content);
}

#[test]
fn state_of_another_file_is_not_used() {
    let (old, new) = (data(15), data(16));
    let (o, n) = (old.clone(), new.clone());
    let server = Server::start(move |req, i| if i == 0 { full(&o, "\"v1\"", Some(100_000)) } else { file_reply(&n, "\"v1\"", req, true) });
    let dir = Dir::new("stale");
    // Part of a file with another checksum (an older catalog entry under the same name).
    assert!(matches!(run(&server.url("/m"), &dir.file(), &old).result, Err(DownloadError::Interrupted { .. })));
    let r = run(&server.url("/m"), &dir.file(), &new);
    assert!(matches!(r.result, Ok(Outcome::Downloaded)), "{:?}", r.result);
    assert_eq!(server.requests()[1].range, None);
    assert_eq!(std::fs::read(dir.file()).unwrap(), new);
}

#[test]
fn complete_part_from_a_crash_is_checked_without_the_network() {
    let content = data(17);
    let server = Server::start(|_, _| Reply::Data { status: 500, headers: vec![("Content-Length".into(), "0".into())], body: vec![], cut: None });
    let dir = Dir::new("complete-part");
    let url = server.url("/m");
    std::fs::write(part_path(&dir.file()), &content).unwrap();
    let state = format!(
        r#"{{"url":"{url}","size":{SIZE},"sha256":"{}","validator":null,"received":{SIZE}}}"#,
        sha(&content)
    );
    std::fs::write(state_path(&dir.file()), state).unwrap();
    let r = run(&url, &dir.file(), &content);
    assert!(matches!(r.result, Ok(Outcome::Downloaded)), "{:?}", r.result);
    assert!(server.requests().is_empty());
    assert_eq!(std::fs::read(dir.file()).unwrap(), content);
    assert_clean(&dir.file());
}

/// A transport whose body hands out the file in pieces, each only after the test lets it.
struct Gated {
    data: Vec<u8>,
    gate: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
}

struct GatedBody {
    data: Vec<u8>,
    at: usize,
    gate: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
}

impl std::io::Read for GatedBody {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.at == self.data.len() {
            return Ok(0);
        }
        let _ = self.gate.lock().unwrap().recv();
        let n = buf.len().min(4096).min(self.data.len() - self.at);
        buf[..n].copy_from_slice(&self.data[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

impl writepilot_core::download::Transport for Gated {
    fn get(&self, _url: &str, _range: Option<&writepilot_core::download::RangeRequest>) -> Result<writepilot_core::download::Response, writepilot_core::download::TransportError> {
        Ok(writepilot_core::download::Response {
            status: 200,
            content_length: Some(self.data.len() as u64),
            content_range: None,
            validator: None,
            body: Box::new(GatedBody { data: self.data.clone(), at: 0, gate: self.gate.clone() }),
        })
    }
}

#[test]
fn a_second_copy_downloading_the_same_file_does_not_touch_it() {
    let dir = Dir::new("two-copies");
    let path = dir.file();
    let content = data(77);
    let (open, gate) = std::sync::mpsc::channel();
    let gate = Arc::new(Mutex::new(gate));
    let sum = sha(&content);
    let first = {
        let (path, content, sum, gate) = (path.clone(), content.clone(), sum.clone(), gate.clone());
        thread::spawn(move || {
            let target = Target { url: "http://x/m", path: &path, size: content.len() as u64, sha256: &sum };
            download(&Gated { data: content, gate }, &target, &AtomicBool::new(false), &mut |_, _| {})
        })
    };
    // Let the first copy write a few pieces, then start the second one while the first is in the middle.
    for _ in 0..3 {
        open.send(()).unwrap();
    }
    while !part_path(&path).exists() || std::fs::metadata(part_path(&path)).unwrap().len() < 3 * 4096 {
        thread::sleep(std::time::Duration::from_millis(5));
    }
    let target = Target { url: "http://x/m", path: &path, size: content.len() as u64, sha256: &sum };
    // The second copy's own connection never waits, so without the lock it would run to the end at once.
    let free = Arc::new(Mutex::new(std::sync::mpsc::channel::<()>().1));
    let second = download(&Gated { data: content.clone(), gate: free }, &target, &AtomicBool::new(false), &mut |_, _| {});
    assert!(matches!(second, Err(DownloadError::Busy)), "{second:?}");
    assert_eq!(std::fs::metadata(part_path(&path)).unwrap().len(), 3 * 4096, "the second copy changed the part");
    // The first one finishes with the right file on disk.
    drop(open);
    assert!(matches!(first.join().unwrap(), Ok(Outcome::Downloaded)));
    assert_eq!(sha(&std::fs::read(&path).unwrap()), sum);
    assert_clean(&path);
    // Once the first is done, the file can be "downloaded" again: it is found in place.
    let (_open, gate) = std::sync::mpsc::channel();
    let again = download(&Gated { data: content, gate: Arc::new(Mutex::new(gate)) }, &target, &AtomicBool::new(false), &mut |_, _| {});
    assert!(matches!(again, Ok(Outcome::AlreadyPresent)), "{again:?}");
}

#[test]
fn cancel_takes_effect_within_seconds_on_a_stalled_connection() {
    // The server sends the head and part of the body, then nothing.
    let content = data(78);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/m", listener.local_addr().unwrap());
    let len = content.len();
    let head = content[..1000].to_vec();
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let _ = read_request(&stream);
        let mut s = stream;
        let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {len}\r\n\r\n");
        let _ = s.write_all(&head);
        let _ = s.flush();
        thread::sleep(std::time::Duration::from_secs(70));
    });
    let dir = Dir::new("stalled");
    let path = dir.file();
    let cancel = Arc::new(AtomicBool::new(false));
    let start = std::time::Instant::now();
    {
        let cancel = cancel.clone();
        thread::spawn(move || {
            thread::sleep(std::time::Duration::from_millis(300));
            cancel.store(true, Ordering::Relaxed);
        });
    }
    let sum = sha(&content);
    let target = Target { url: &url, path: &path, size: len as u64, sha256: &sum };
    let r = download(&HttpTransport::new(), &target, &cancel, &mut |_, _| {});
    let took = start.elapsed();
    assert!(matches!(r, Err(DownloadError::Cancelled { received: 1000 })), "{r:?}");
    assert!(took < std::time::Duration::from_secs(8), "cancel took {took:?}");
}
