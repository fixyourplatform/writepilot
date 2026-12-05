//! Cloud Rewrite behind [`CloudRewriter`]: a request runs in its own thread through
//! `writepilot_core::cloud::CloudClient`, its parts and its end come back to the loop as [`Input::Cloud`]. The key is
//! read by the client from the user's file on every request and never passes through here.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use writepilot_core::cloud::{CloudClient, CloudSettings, Flow};
use writepilot_core::rewrite::RewriteRequest;

use crate::{Feed, Input};

/// What a cloud Rewrite sends back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudReply {
    /// The next piece of the variant.
    Part(String),
    /// The whole variant, finished and checked.
    Done(String),
    /// Why there is no variant; never holds the key.
    Failed(String),
}

/// The cloud path of Rewrite. Neither call blocks the loop.
pub trait CloudRewriter {
    /// Starts request `id`; replies come back as [`Input::Cloud`].
    fn start(&mut self, id: u64, settings: &CloudSettings, request: &RewriteRequest);
    /// Drops request `id`: nothing more comes for it.
    fn cancel(&mut self, id: u64);
}

/// One thread per request; a cancelled request stops at its next part.
pub struct CloudThreads {
    feed: Feed,
    client: Arc<CloudClient>,
    live: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>>,
}

impl CloudThreads {
    pub fn new(feed: Feed) -> CloudThreads {
        CloudThreads {
            feed,
            client: Arc::new(CloudClient::new()),
            live: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl Drop for CloudThreads {
    fn drop(&mut self) {
        let mut live = self.live.lock().unwrap_or_else(|error| error.into_inner());
        for (_, stop) in live.drain() { stop.store(true, Ordering::SeqCst); }
        // The transport observes cancellation at its next part. An already
        // blocked HTTP call retains the existing transport deadline; never join it.
    }
}

impl CloudRewriter for CloudThreads {
    fn start(&mut self, id: u64, settings: &CloudSettings, request: &RewriteRequest) {
        let stop = Arc::new(AtomicBool::new(false));
        if let Ok(mut live) = self.live.lock() {
            live.insert(id, stop.clone());
        }
        let (feed, client, live) = (self.feed.clone(), self.client.clone(), self.live.clone());
        let (settings, request) = (settings.clone(), request.clone());
        let spawned = std::thread::Builder::new()
            .name("writepilot-runtime-cloud".into())
            .spawn(move || {
                let mut on_part = |part: &str| {
                    if stop.load(Ordering::SeqCst) {
                        return Flow::Stop;
                    }
                    let reply = CloudReply::Part(part.to_string());
                    if feed.send(Input::Cloud { id, reply }) {
                        Flow::Continue
                    } else {
                        Flow::Stop
                    }
                };
                let result = client.rewrite(&settings, &request, &mut on_part);
                if let Ok(mut l) = live.lock() {
                    l.remove(&id);
                }
                if !stop.load(Ordering::SeqCst) {
                    let reply = match result {
                        Ok(text) => CloudReply::Done(text),
                        Err(e) => CloudReply::Failed(e.message_en()),
                    };
                    feed.send(Input::Cloud { id, reply });
                }
            });
        if spawned.is_err() {
            self.feed.send(Input::Cloud {
                id,
                reply: CloudReply::Failed("the cloud request could not start".into()),
            });
        }
    }

    fn cancel(&mut self, id: u64) {
        if let Some(stop) = self.live.lock().ok().and_then(|mut l| l.remove(&id)) {
            stop.store(true, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::Duration;

    use writepilot_core::cloud::Provider;

    use super::*;
    use crate::Msg;

    const KEY: &str = "sk-test-not-a-real-key-123";

    /// A pretend OpenAI server on 127.0.0.1 answering one request with a finished stream; returns the base address
    /// and the raw request it got.
    fn server(events: &'static [&'static str]) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!(
            "http://127.0.0.1:{}/v1",
            listener.local_addr().unwrap().port()
        );
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut conn, _)) = listener.accept() else {
                return;
            };
            let mut raw = Vec::new();
            let mut byte = [0u8; 1];
            while !raw.ends_with(b"\r\n\r\n") && conn.read(&mut byte).unwrap_or(0) == 1 {
                raw.push(byte[0]);
            }
            let head = String::from_utf8_lossy(&raw).to_string();
            let len = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse().unwrap_or(0))
                })
                .unwrap_or(0);
            let mut body = vec![0u8; len];
            let _ = conn.read_exact(&mut body);
            let _ = tx.send(head + &String::from_utf8_lossy(&body));
            let mut out =
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
                    .to_vec();
            for e in events {
                out.extend_from_slice(e.as_bytes());
                out.extend_from_slice(b"\n\n");
            }
            let _ = conn.write_all(&out);
        });
        (base, rx)
    }

    const STREAM: [&str; 3] = [
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"Fixed \"}",
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"text.\"}",
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"Fixed text.\"}]}]}}",
    ];

    #[test]
    fn dropping_cloud_threads_cancels_all_live_requests_without_transport_or_waiting() {
        let (feed, _receiver) = mpsc::channel();
        let cloud = CloudThreads::new(Feed(feed));
        let live = cloud.live.clone();
        let first = Arc::new(AtomicBool::new(false));
        let second = Arc::new(AtomicBool::new(false));
        {
            let mut requests = live.lock().unwrap();
            requests.insert(1, first.clone());
            requests.insert(2, second.clone());
        }
        drop(cloud);
        assert!(first.load(Ordering::Acquire) && second.load(Ordering::Acquire));
        assert!(live.lock().unwrap().is_empty());
    }

    #[test]
    fn a_cloud_rewrite_streams_its_parts_back_into_the_loop_and_keeps_the_key_out_of_them() {
        let (base, requests) = server(&STREAM);
        let dir =
            std::env::temp_dir().join(format!("writepilot-runtime-cloud-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let key_file = dir.join("key.txt");
        std::fs::write(&key_file, KEY).unwrap();
        let mut settings = CloudSettings::default();
        settings.choose_cloud(Provider::OpenAi, &base, "test-model", key_file);
        let request = RewriteRequest {
            instruction: "Fix the text.".into(),
            text: "{\"source_text\":\"fixd text\"}".into(),
            max_tokens: 100,
            local_max_tokens: 100,
        };

        let (tx, rx) = mpsc::channel();
        let mut cloud = CloudThreads::new(Feed(tx));
        cloud.start(7, &settings, &request);
        let mut replies = Vec::new();
        while let Ok(Msg::Input(Input::Cloud { id, reply })) =
            rx.recv_timeout(Duration::from_secs(10))
        {
            assert_eq!(id, 7);
            let end = !matches!(reply, CloudReply::Part(_));
            replies.push(reply);
            if end {
                break;
            }
        }
        assert_eq!(
            replies,
            [
                CloudReply::Part("Fixed ".into()),
                CloudReply::Part("text.".into()),
                CloudReply::Done("Fixed text.".into())
            ]
        );
        let raw = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(raw.starts_with("POST /v1/responses"), "{raw}");
        assert!(
            raw.contains("fixd text"),
            "the request carries the text as data"
        );
        assert!(replies.iter().all(|r| !format!("{r:?}").contains(KEY)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cloud_rewrite_without_consent_fails_without_a_request() {
        let (tx, rx) = mpsc::channel();
        let mut cloud = CloudThreads::new(Feed(tx));
        let request = RewriteRequest {
            instruction: "Fix.".into(),
            text: "t".into(),
            max_tokens: 10,
            local_max_tokens: 10,
        };
        cloud.start(1, &CloudSettings::default(), &request);
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Msg::Input(Input::Cloud {
                reply: CloudReply::Failed(reason),
                ..
            })) => {
                assert!(reason.contains("off"), "{reason}")
            }
            _ => panic!("a refusal"),
        }
    }
}
