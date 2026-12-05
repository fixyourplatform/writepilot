//! Bounded asynchronous journal and sender. Recording never performs network or disk I/O.
//!
//! Three modes: on — the journal is kept and sent; off — the user's refusal, the journal on disk is
//! discarded and nothing is sent; paused — the user's choice is not known this run (the settings file could not be
//! read, or a damaged one was replaced): nothing is recorded, written, discarded or sent, the journal of an earlier
//! session stays on disk until the user chooses.

use super::{Report, event, now_ms};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
    mpsc::{self, SyncSender},
};
use std::time::{Duration, Instant};

#[derive(Clone, Serialize, Deserialize)]
pub struct Status {
    pub enabled: bool,
    pub last_sent_ms: Option<u64>,
    pub pending: bool,
    #[serde(deserialize_with = "known_state")]
    pub state: StateName,
}

/// An alias: serde would borrow a written-out `&'static str` from the input and then could not parse from a value.
pub type StateName = &'static str;

/// The states the recorder sets; another value in a sample of the window contract is an error.
const STATES: [&str; 5] = ["idle", "disabled", "paused", "sent", "retry"];

fn known_state<'de, D: serde::Deserializer<'de>>(d: D) -> Result<&'static str, D::Error> {
    let s = String::deserialize(d)?;
    STATES.into_iter().find(|k| *k == s).ok_or_else(|| serde::de::Error::custom(format!("unknown telemetry state {s}")))
}

pub struct Recorder {
    control: Arc<AtomicU64>,
    queue: SyncSender<(u64, Value)>,
    status: Arc<Mutex<Status>>,
    clean_path: PathBuf,
    session: String,
}

/// What the sender may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reports {
    On,
    Off,
    Paused,
}

impl From<bool> for Reports {
    fn from(enabled: bool) -> Self {
        if enabled { Reports::On } else { Reports::Off }
    }
}

// The control word: the mode in the two low bits, a generation above them that grows with every change of the mode.
const OFF: u64 = 0;
const ON: u64 = 1;
const PAUSED: u64 = 2;
const MODE: u64 = 3;
const STEP: u64 = 4;

fn bits(mode: Reports) -> u64 {
    match mode {
        Reports::On => ON,
        Reports::Off => OFF,
        Reports::Paused => PAUSED,
    }
}

fn idle_state(mode: u64) -> &'static str {
    if mode == PAUSED { "paused" } else { "disabled" }
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Recorder {
    pub fn start(directory: PathBuf, version: &str, mode: impl Into<Reports>) -> Self {
        Self::start_with(
            directory,
            version,
            mode,
            super::send,
            Duration::from_secs(15),
            Duration::from_secs(300),
        )
    }

    pub fn start_with_recovery(
        directory: PathBuf,
        version: &str,
        mode: impl Into<Reports>,
        recover: impl Fn(&mut Report) + Send + 'static,
    ) -> Self {
        Self::start_inner(
            directory,
            version,
            mode.into(),
            super::send,
            Duration::from_secs(15),
            Duration::from_secs(300),
            recover,
        )
    }

    pub(crate) fn start_with(
        directory: PathBuf,
        version: &str,
        mode: impl Into<Reports>,
        send: impl Fn(&Report) -> bool + Send + 'static,
        first_delay: Duration,
        retry_delay: Duration,
    ) -> Self {
        Self::start_inner(
            directory,
            version,
            mode.into(),
            send,
            first_delay,
            retry_delay,
            |_| {},
        )
    }

    fn start_inner(
        directory: PathBuf,
        version: &str,
        mode: Reports,
        send: impl Fn(&Report) -> bool + Send + 'static,
        first_delay: Duration,
        retry_delay: Duration,
        recover: impl Fn(&mut Report) + Send + 'static,
    ) -> Self {
        let initial_control = bits(mode);
        let enabled = mode == Reports::On;
        let control = Arc::new(AtomicU64::new(initial_control));
        let status = Arc::new(Mutex::new(Status {
            enabled,
            last_sent_ms: None,
            pending: false,
            state: if enabled { "idle" } else { idle_state(initial_control) },
        }));
        let (tx, rx) = mpsc::sync_channel(256);
        let initial = Report::new(version);
        let session = initial.session_id.clone();
        let clean_path = directory.join("clean-session");
        let result = Self {
            control: control.clone(),
            queue: tx,
            status: status.clone(),
            clean_path: clean_path.clone(),
            session,
        };
        let _ = std::thread::Builder::new().name("technical-reports".into()).spawn(move || {
            let current_path = directory.join("current.json");
            let pending_path = directory.join("pending.json");
            let mut current = initial;
            let mut pending = None;
            let mut active = false;
            let mut dirty = false;
            let mut next_send = Instant::now() + first_delay;
            let mut generation = initial_control;
            loop {
                let state = control.load(Ordering::SeqCst);
                let mode = state & MODE;
                let on = mode == ON;
                if state != generation {
                    // Leaving the pause for «on» keeps the journal of the earlier session: the user has now agreed.
                    // Any other change starts over (an opt-out discards).
                    if !(generation & MODE == PAUSED && on) {
                        discard(&current_path, &pending_path, &clean_path);
                    }
                    pending = None;
                    current.events.clear();
                    current.report_id = super::identifier();
                    active = false;
                    dirty = false;
                    generation = state;
                }
                if on && !active {
                    let _ = std::fs::create_dir_all(&directory);
                    pending = Report::load(&pending_path);
                    if let Some(mut old) = Report::load(&current_path) {
                        old.clean_exit = std::fs::read_to_string(&clean_path).ok().as_deref() == Some(old.session_id.as_str());
                        old.previous_unclean = !old.clean_exit;
                        if old.previous_unclean {
                            // The last logged event precedes the crash; WER can arrive after it. Search until this
                            // restart, not only until that last log timestamp.
                            old.observed_ms = now_ms();
                            recover(&mut old);
                        }
                        // Recovery changes the payload, so it is a new report even if the last live snapshot
                        // already reached the receiver (same ID with different bytes is correctly rejected).
                        old.push(&json!({"event": if old.previous_unclean { "previous_unclean" } else { "process_exit" }}));
                        // Two bounded reports: retain the most recent session when several starts occur offline.
                        pending = Some(old);
                    }
                    if let Some(old) = &pending { let _ = old.save(&pending_path); }
                    current.push(&json!({"event":"start"}));
                    let _ = current.save(&current_path);
                    active = true;
                    dirty = true;
                    next_send = Instant::now() + first_delay;
                } else if !on && active {
                    if mode == OFF {
                        discard(&current_path, &pending_path, &clean_path);
                    }
                    pending = None;
                    current.events.clear();
                    current.report_id = super::identifier();
                    active = false;
                    dirty = false;
                } else if mode == OFF {
                    // Opting out in settings before startup must also discard an old, unsent journal.
                    discard(&current_path, &pending_path, &clean_path);
                }

                let mut changed = false;
                match rx.recv_timeout(Duration::from_millis(250)) {
                    Ok((epoch, line)) if active && epoch == generation && control.load(Ordering::SeqCst) == generation => {
                        current.push(&line);
                        changed = true;
                        for _ in 0..256 {
                            let Ok((epoch, line)) = rx.try_recv() else { break };
                            if epoch == generation { current.push(&line); }
                        }
                    }
                    Ok(_) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
                if control.load(Ordering::SeqCst) != generation || generation & MODE != ON {
                    let mut s = locked(&status);
                    s.enabled = false; s.pending = false; s.state = idle_state(generation & MODE);
                    continue;
                }
                if changed {
                    dirty = true;
                    let _ = current.save(&current_path);
                }
                {
                    let mut s = locked(&status);
                    s.enabled = true;
                    s.pending = pending.is_some() || dirty;
                    if s.state == "disabled" || s.state == "paused" { s.state = "idle"; }
                }
                if Instant::now() < next_send || (!dirty && pending.is_none()) { continue; }
                // A failed report keeps the same ID for deduplication. Never send while disabled.
                let report = pending.as_ref().unwrap_or(&current);
                // Saving the journal can block on disk. Recheck after that I/O, at the transport boundary.
                if control.load(Ordering::SeqCst) != generation || generation & MODE != ON {
                    continue;
                }
                let success = send(report);
                if success {
                    if pending.take().is_some() { let _ = std::fs::remove_file(&pending_path); }
                    else { dirty = false; }
                    let mut s = locked(&status);
                    s.last_sent_ms = Some(now_ms()); s.state = "sent"; s.pending = pending.is_some() || dirty;
                } else { locked(&status).state = "retry"; }
                next_send = Instant::now() + retry_delay;
            }
        });
        result
    }

    pub fn record(&self, line: &Value) {
        let generation = self.control.load(Ordering::SeqCst);
        if generation & MODE == ON {
            if let Some(line) = event(line) {
                let _ = self.queue.try_send((generation, line));
            }
        }
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.set_mode(enabled.into());
    }

    pub fn set_mode(&self, mode: Reports) {
        let mode = bits(mode);
        let _ = self
            .control
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |old| {
                (old & MODE != mode).then_some((old & !MODE).wrapping_add(STEP) | mode)
            });
        let mut s = locked(&self.status);
        s.enabled = mode == ON;
        if mode != ON {
            s.pending = false;
            s.state = idle_state(mode);
        }
    }

    pub fn status(&self) -> Status {
        locked(&self.status).clone()
    }

    /// A tiny synchronous marker makes normal shutdown distinguishable even if HTTP is in progress.
    /// A missing marker means "unclean", not necessarily a crash (power loss/forced termination count too).
    pub fn finish(&self) {
        if self.control.load(Ordering::SeqCst) & MODE == ON {
            let _ = std::fs::write(&self.clean_path, &self.session);
        }
    }
}

fn discard(current: &PathBuf, pending: &PathBuf, clean: &PathBuf) {
    for path in [
        current.clone(),
        pending.clone(),
        clean.clone(),
        current.with_extension("tmp"),
        pending.with_extension("tmp"),
    ] {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn temp() -> PathBuf {
        let p = std::env::temp_dir().join(format!("wp-technical-{}", super::super::identifier()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }
    fn wait_for(f: impl Fn() -> bool) {
        let until = Instant::now() + Duration::from_secs(4);
        while !f() {
            assert!(
                Instant::now() < until,
                "worker did not reach the expected state"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    #[test]
    fn disabled_start_discards_old_journal_and_never_calls_transport() {
        let dir = temp();
        Report::new("0.1.0-20261115-abcdef0")
            .save(&dir.join("current.json"))
            .unwrap();
        std::fs::write(dir.join("current.tmp"), b"interrupted current save").unwrap();
        std::fs::write(dir.join("pending.tmp"), b"interrupted pending save").unwrap();
        let r = Recorder::start_with(
            dir.clone(),
            "0.1.0-20261115-abcdef0",
            false,
            |_| panic!("opt-out sent data"),
            Duration::ZERO,
            Duration::ZERO,
        );
        r.record(&json!({"event":"runtime","engine":"ready"}));
        wait_for(|| {
            !dir.join("current.json").exists()
                && !dir.join("current.tmp").exists()
                && !dir.join("pending.tmp").exists()
        });
        assert!(!r.status().enabled);
        drop(r);
    }
    #[test]
    fn paused_start_keeps_old_journal_records_nothing_and_never_calls_transport() {
        let dir = temp();
        Report::new("0.1.0-20261115-abcdef0").save(&dir.join("current.json")).unwrap();
        let before = std::fs::read(dir.join("current.json")).unwrap();
        let r = Recorder::start_with(dir.clone(), "0.1.0-20261115-abcdef0", Reports::Paused, |_| panic!("paused sent data"), Duration::ZERO, Duration::ZERO);
        r.record(&json!({"event":"runtime","engine":"ready"}));
        // several turns of the worker (250 ms each)
        std::thread::sleep(Duration::from_millis(900));
        assert_eq!(std::fs::read(dir.join("current.json")).unwrap(), before, "the journal of the earlier session is kept as it was");
        assert!(!dir.join("pending.json").exists());
        let status = r.status();
        assert!(!status.enabled);
        assert_eq!(status.state, "paused");
        r.finish();
        assert!(!dir.join("clean-session").exists(), "a paused run leaves no marker");
        drop(r);
    }

    #[test]
    fn leaving_the_pause_for_on_sends_the_kept_journal_and_for_off_discards_it() {
        let dir = temp();
        let old = Report::new("0.1.0-20261115-abcdef0");
        old.save(&dir.join("current.json")).unwrap();
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let copies = delivered.clone();
        let r = Recorder::start_with(dir.clone(), "0.1.0-20261115-abcdef0", Reports::Paused, move |report| { locked(&copies).push(report.clone()); true }, Duration::ZERO, Duration::from_secs(300));
        std::thread::sleep(Duration::from_millis(400));
        assert!(locked(&delivered).is_empty());
        r.set_mode(Reports::On);
        wait_for(|| !locked(&delivered).is_empty());
        assert_eq!(locked(&delivered)[0].session_id, old.session_id, "the earlier session goes first");
        drop(r);

        let dir = temp();
        Report::new("0.1.0-20261115-abcdef0").save(&dir.join("current.json")).unwrap();
        let r = Recorder::start_with(dir.clone(), "0.1.0-20261115-abcdef0", Reports::Paused, |_| panic!("opt-out sent data"), Duration::ZERO, Duration::ZERO);
        r.set_mode(Reports::Off);
        wait_for(|| !dir.join("current.json").exists());
        assert_eq!(r.status().state, "disabled");
        drop(r);
    }

    #[test]
    fn clean_restart_has_new_report_id_so_server_dedup_does_not_reject_it() {
        let dir = temp();
        let old = Report::new("0.1.0-20261115-abcdef0");
        old.save(&dir.join("current.json")).unwrap();
        std::fs::write(dir.join("clean-session"), &old.session_id).unwrap();
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let copies = delivered.clone();
        let r = Recorder::start_with(
            dir,
            "0.1.0-20261115-abcdef0",
            true,
            move |report| {
                locked(&copies).push(report.clone());
                true
            },
            Duration::ZERO,
            Duration::from_secs(300),
        );
        wait_for(|| !locked(&delivered).is_empty());
        let reports = locked(&delivered);
        assert!(reports[0].clean_exit);
        assert!(!reports[0].previous_unclean);
        assert_ne!(reports[0].report_id, old.report_id);
        assert_eq!(reports[0].session_id, old.session_id);
        assert_eq!(reports[0].events.last().unwrap()["event"], "process_exit");
        drop(r);
    }

    #[test]
    fn rapid_off_on_discards_old_queue_even_during_an_inflight_request() {
        let dir = temp();
        let reports = Arc::new(Mutex::new(Vec::new()));
        let copies = reports.clone();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let r = Recorder::start_with(
            dir.clone(),
            "0.1.0-20261115-abcdef0",
            true,
            move |report| {
                let first = locked(&copies).is_empty();
                locked(&copies).push(report.clone());
                if first {
                    started_tx.send(()).unwrap();
                    release_rx.recv_timeout(Duration::from_secs(3)).unwrap();
                }
                true
            },
            Duration::ZERO,
            Duration::from_millis(30),
        );
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        for _ in 0..200 {
            r.record(&json!({"event":"runtime","latency_ms":999}));
        }
        r.set_enabled(false);
        r.set_enabled(true);
        release_tx.send(()).unwrap();
        wait_for(|| locked(&reports).len() >= 2);
        r.record(&json!({"event":"runtime","latency_ms":7}));
        wait_for(|| {
            locked(&reports)
                .iter()
                .any(|report| report.events.iter().any(|event| event["latency_ms"] == 7))
        });
        assert!(
            locked(&reports)
                .iter()
                .skip(1)
                .all(|report| report.events.iter().all(|event| event["latency_ms"] != 999))
        );
        drop(r);
    }
    #[test]
    fn previous_unclean_session_is_reported_and_offline_failure_is_retried() {
        let dir = temp();
        Report::new("0.1.0-20261115-abcdef0")
            .save(&dir.join("current.json"))
            .unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let c = calls.clone();
        let r = Recorder::start_with(
            dir.clone(),
            "0.1.0-20261115-abcdef0",
            true,
            move |report| {
                let mut calls = locked(&c);
                calls.push(report.clone());
                calls.len() > 1
            },
            Duration::ZERO,
            Duration::from_millis(30),
        );
        wait_for(|| r.status().last_sent_ms.is_some());
        let history = locked(&calls);
        assert!(history[0].previous_unclean);
        assert_eq!(history[0].report_id, history[1].report_id);
        assert!(history[0].bytes().is_some());
        drop(history);
        r.finish();
        assert_eq!(
            std::fs::read_to_string(dir.join("clean-session")).unwrap(),
            r.session
        );
        r.set_enabled(false);
        wait_for(|| !dir.join("current.json").exists() && !dir.join("pending.json").exists());
        drop(r);
    }
}
