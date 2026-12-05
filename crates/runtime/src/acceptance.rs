//! One accepted edit owns its target, cancellation, effect tail and hook lease.
use crate::Target;
#[cfg(any(windows, test))]
use std::sync::{
    Arc,
    mpsc::{self, Receiver},
};
#[cfg(any(windows, test))]
use std::time::Instant;
#[cfg(any(windows, test))]
use writepilot_hook::InputError;
pub use writepilot_hook::{AcceptCancellation, AcceptLease, AcceptOutcome, MutationRisk};

/// Closed, text-free reasons for abandoning an acceptance. These describe the observed
/// boundary only; cancellation does not prove that the recipient rejected the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptanceCancelReason {
    Shutdown,
    SettingsChanged,
    KeyPassed,
    FocusChanged,
    ReadingTargetChanged,
    ReadingContextChanged {
        before_changed: bool,
        after_changed: bool,
        selection_present: bool,
        composing: bool,
        unreadable: bool,
        read_only: bool,
    },
    WindowMoving,
    ResultTargetChanged,
    ResultCancelled,
    DeadlineExpired,
}

impl AcceptanceCancelReason {
    /// Closed wire label and six context-change bits; never includes the observed text.
    pub fn diagnostic_fields(self) -> (&'static str, u8) {
        match self {
            Self::Shutdown => ("shutdown", 0),
            Self::SettingsChanged => ("settings_changed", 0),
            Self::KeyPassed => ("key_passed", 0),
            Self::FocusChanged => ("focus_changed", 0),
            Self::ReadingTargetChanged => ("reading_target_changed", 0),
            Self::ReadingContextChanged { before_changed, after_changed, selection_present,
                composing, unreadable, read_only } => ("reading_context_changed",
                    u8::from(before_changed) | (u8::from(after_changed) << 1)
                    | (u8::from(selection_present) << 2) | (u8::from(composing) << 3)
                    | (u8::from(unreadable) << 4) | (u8::from(read_only) << 5)),
            Self::WindowMoving => ("window_moving", 0),
            Self::ResultTargetChanged => ("result_target_changed", 0),
            Self::ResultCancelled => ("result_cancelled", 0),
            Self::DeadlineExpired => ("deadline_expired", 0),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AcceptRequest {
    pub id: u64,
    pub target: Target,
    pub text: String,
    pub before: String,
    pub after: String,
    pub lease: AcceptLease,
    pub cancellation: AcceptCancellation,
    pub clearance: Option<overlay::InputClearance>,
}

#[derive(Debug, Clone)]
pub struct AcceptResult {
    pub id: u64,
    pub target: Target,
    pub lease: AcceptLease,
    pub outcome: AcceptOutcome,
}

pub(crate) struct PendingAcceptance {
    pub request: AcceptRequest,
    pub effects: Vec<writepilot_core::suggest::Effect>,
    pub reading: Option<crate::Reading>,
}

#[cfg(any(windows, test))]
pub(crate) struct AcceptanceWorker {
    sender: Option<mpsc::SyncSender<crate::acceptance::AcceptRequest>>,
    results: Receiver<crate::acceptance::AcceptResult>,
    busy: Arc<std::sync::atomic::AtomicBool>,
    pending: Vec<crate::acceptance::AcceptResult>,
    cancellation: Option<writepilot_hook::AcceptCancellation>,
    finish_clipboard: Option<Box<dyn FnOnce() + Send>>,
}

#[cfg(any(windows, test))]
impl AcceptanceWorker {
    pub(crate) fn poll(&mut self) -> Vec<AcceptResult> {
        let mut results = std::mem::take(&mut self.pending);
        results.extend(self.results.try_iter());
        results
    }

    #[cfg(test)]
    fn start(execute: impl FnMut(&AcceptRequest) -> AcceptOutcome + Send + 'static) -> Self {
        Self::start_with_clipboard(execute, || None, || {}, || {})
    }

    pub(crate) fn start_with_clipboard(
        mut execute: impl FnMut(&AcceptRequest) -> AcceptOutcome + Send + 'static,
        clipboard_deadline: impl Fn() -> Option<Instant> + Send + 'static,
        restore_due_clipboard: impl Fn() + Send + 'static,
        finish_clipboard: impl FnOnce() + Send + 'static,
    ) -> Self {
        let (tx, rx) = mpsc::sync_channel::<crate::acceptance::AcceptRequest>(1);
        let (out, results) = mpsc::channel();
        let busy = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = busy.clone();
        let started = std::thread::Builder::new()
            .name("writepilot-acceptance".into())
            .spawn(move || {
                loop {
                    let request = match clipboard_deadline() {
                        Some(deadline) => match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                            Ok(request) => request,
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                restore_due_clipboard();
                                continue;
                            }
                        },
                        None => match rx.recv() {
                            Ok(request) => request,
                            Err(_) => break,
                        },
                    };
                    let outcome = if await_clearance(&request) { execute(&request) }
                        else { AcceptOutcome::refused(InputError::TargetCheckUnavailable(
                            "the preceding suggestion did not leave the screen before input".into())) };
                    flag.store(false, std::sync::atomic::Ordering::Release);
                    if out
                        .send(crate::acceptance::AcceptResult {
                            id: request.id,
                            target: request.target,
                            lease: request.lease,
                            outcome,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });
        Self {
            sender: started.ok().map(|_| tx),
            results,
            busy,
            pending: Vec::new(),
            cancellation: None,
            finish_clipboard: Some(Box::new(finish_clipboard)),
        }
    }
    pub(crate) fn submit(&mut self, request: AcceptRequest) {
        use std::sync::atomic::Ordering;
        let refused = crate::acceptance::AcceptResult {
            id: request.id,
            target: request.target.clone(),
            lease: request.lease,
            outcome: writepilot_hook::AcceptOutcome::refused(InputError::TargetCheckUnavailable(
                "the previous acceptance is still finishing".into(),
            )),
        };
        if self.busy.swap(true, Ordering::AcqRel) {
            self.pending.push(refused);
            return;
        }
        self.cancellation = Some(request.cancellation.clone());
        if self
            .sender
            .as_ref()
            .is_none_or(|s| s.try_send(request).is_err())
        {
            self.busy.store(false, Ordering::Release);
            self.pending.push(refused);
        }
    }
}

#[cfg(any(windows, test))]
fn await_clearance(request: &AcceptRequest) -> bool {
    let Some(clearance) = &request.clearance else { return !request.cancellation.cancelled(); };
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
    loop {
        if request.cancellation.cancelled() { return false; }
        match clearance.status() {
            overlay::InputClearanceStatus::Cleared => return true,
            overlay::InputClearanceStatus::Failed => return false,
            overlay::InputClearanceStatus::Pending if std::time::Instant::now() >= deadline => return false,
            overlay::InputClearanceStatus::Pending => std::thread::sleep(std::time::Duration::from_millis(1)),
        }
    }
}
#[cfg(any(windows, test))]
impl Drop for AcceptanceWorker {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancellation.take() {
            cancel.cancel();
        }
        self.sender.take();
        // Return the published clipboard even when the process is about to exit. The
        // cleanup callback does not join the worker or wait for a blocked UIA provider.
        if let Some(finish) = self.finish_clipboard.take() {
            finish();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn request(id: u64) -> AcceptRequest {
        AcceptRequest {
            id,
            target: Target {
                foreground: 1,
                focus: 2,
                pid: 3,
                element: 4,
                element_id: vec![4],
            },
            text: " word".into(),
            before: "A".into(),
            after: String::new(),
            lease: AcceptLease {
                generation: id,
                acceptance: id,
                deadline_ms: 1500,
            },
            cancellation: AcceptCancellation::default(),
            clearance: None,
        }
    }

    #[test]
    fn confirmed_results_precede_the_quiet_period_and_idle_restores_once() {
        use std::{sync::Mutex, time::Instant};
        let deadline = Arc::new(Mutex::new(None));
        let restore_deadline = deadline.clone();
        let receive_deadline = deadline.clone();
        let finish_deadline = deadline.clone();
        let (restored, restores) = mpsc::channel();
        let expected_deadline = deadline.clone();
        let mut worker = AcceptanceWorker::start_with_clipboard(
            move |_| {
                *deadline.lock().unwrap() = Some(Instant::now() + Duration::from_millis(150));
                AcceptOutcome { mutation: MutationRisk::Confirmed, result: Ok(()) }
            },
            move || *receive_deadline.lock().unwrap(),
            move || {
                if let Some(expected) = restore_deadline.lock().unwrap().take() {
                    restored.send((expected, Instant::now())).unwrap();
                }
            },
            move || assert!(finish_deadline.lock().unwrap().is_none()),
        );
        let mut deadlines = Vec::new();
        for id in [1, 2] {
            worker.submit(request(id));
            let result = worker.results.recv_timeout(Duration::from_millis(150)).unwrap();
            assert_eq!(result.id, id);
            assert_eq!(result.outcome.mutation, MutationRisk::Confirmed);
            assert!(result.outcome.result.is_ok());
            let deadline = expected_deadline.lock().unwrap().unwrap();
            assert!(Instant::now() < deadline, "result was published inside the quiet period");
            deadlines.push(deadline);
        }
        assert!(deadlines[1] > deadlines[0]);
        let (expected, actual) = restores.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(expected, deadlines[1]);
        assert!(actual >= deadlines[1]);
        assert!(matches!(restores.recv_timeout(Duration::from_millis(175)), Err(mpsc::RecvTimeoutError::Timeout)));
    }

    #[test]
    fn dropping_worker_returns_the_pending_clipboard_before_returning() {
        use std::{sync::Mutex, time::Instant};
        let pending = Arc::new(Mutex::new(None));
        let receive = pending.clone();
        let finish = pending.clone();
        let (restored, restores) = mpsc::channel();
        let mut worker = AcceptanceWorker::start_with_clipboard(
            move |_| {
                *pending.lock().unwrap() = Some(Instant::now() + Duration::from_secs(5));
                AcceptOutcome { mutation: MutationRisk::Confirmed, result: Ok(()) }
            },
            move || *receive.lock().unwrap(),
            || panic!("shutdown must finish the pending restore"),
            move || {
                assert!(finish.lock().unwrap().take().is_some());
                restored.send(()).unwrap();
            },
        );
        worker.submit(request(1));
        assert_eq!(worker.results.recv_timeout(Duration::from_secs(1)).unwrap().id, 1);
        drop(worker);
        assert_eq!(restores.try_recv(), Ok(()));
    }

    #[test]
    fn one_worker_keeps_submit_nonblocking_and_refuses_overlap_without_mutation() {
        let (entered, started) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        let mut worker = AcceptanceWorker::start(move |r| {
            entered.send(r.id).unwrap();
            wait.recv().unwrap();
            done.send(()).unwrap();
            AcceptOutcome {
                mutation: MutationRisk::Confirmed,
                result: Ok(()),
            }
        });
        worker.submit(request(1));
        assert_eq!(started.recv_timeout(Duration::from_secs(1)).unwrap(), 1);
        worker.submit(request(2));
        let result = worker.poll();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].id, 2);
        assert_eq!(result[0].outcome.mutation, MutationRisk::None);
        assert!(result[0].outcome.result.is_err());
        resume.send(()).unwrap();
        finished.recv_timeout(Duration::from_secs(1)).unwrap();
    }

    #[test]
    fn dropping_worker_cancels_slow_operation_without_waiting_for_it() {
        let (entered, started) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let (observed, outcome) = mpsc::channel();
        let mut worker = AcceptanceWorker::start(move |r| {
            entered.send(()).unwrap();
            wait.recv().unwrap();
            observed.send(r.cancellation.cancelled()).unwrap();
            AcceptOutcome::refused(InputError::KeyboardDelayExpired)
        });
        worker.submit(request(1));
        started.recv_timeout(Duration::from_secs(1)).unwrap();
        drop(worker);
        resume.send(()).unwrap();
        assert!(outcome.recv_timeout(Duration::from_secs(1)).unwrap());
    }

    #[test]
    fn renderer_clearance_precedes_input_and_failure_refuses_without_mutation() {
        let (entered, calls) = mpsc::channel();
        let mut worker = AcceptanceWorker::start(move |r| {
            entered.send(r.id).unwrap();
            AcceptOutcome { mutation: MutationRisk::Confirmed, result: Ok(()) }
        });
        let clearance = overlay::InputClearance::pending();
        let mut first = request(1);
        first.clearance = Some(clearance.clone());
        worker.submit(first);
        assert!(calls.recv_timeout(Duration::from_millis(25)).is_err(),
            "no clipboard or native input before the previous hint leaves the desktop");
        clearance.complete(true);
        assert_eq!(calls.recv_timeout(Duration::from_secs(1)).unwrap(), 1);
        let until = std::time::Instant::now() + Duration::from_secs(1);
        loop {
            if !worker.poll().is_empty() { break; }
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(Duration::from_millis(1));
        }
        let failed = overlay::InputClearance::pending(); failed.fail();
        let mut second = request(2); second.clearance = Some(failed);
        worker.submit(second);
        let until = std::time::Instant::now() + Duration::from_secs(1);
        loop {
            let results = worker.poll();
            if let Some(result) = results.first() {
                assert_eq!(result.outcome.mutation, MutationRisk::None);
                assert!(result.outcome.result.is_err());
                break;
            }
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(calls.try_recv().is_err(), "a failed clear cannot execute input");
    }
}
