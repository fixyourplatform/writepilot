//! A blocking call into another application, run in a thread of its own with a deadline (the field
//! reader does the same for MSAA): an application that does not answer holds that thread, not the loop. The loop
//! waits for the answer at most the deadline; a call that did not end by then goes on in its thread, and until it ends
//! a new call is refused instead of piling up threads behind the same application.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

/// Why a call gave no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Late {
    /// A call that did not end earlier still runs.
    Busy,
    /// The call did not end within the deadline; it goes on in its thread.
    TimedOut,
}

/// Calls of one kind, one at a time.
#[derive(Debug, Default)]
pub struct Deadline {
    busy: Arc<AtomicBool>,
}

impl Deadline {
    pub fn new() -> Deadline {
        Deadline::default()
    }

    /// `f` in its own thread; its result if it ends within `limit`.
    pub fn run<T: Send + 'static>(
        &self,
        limit: Duration,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, Late> {
        self.run_with_abandoned_result(limit, f, |_| {})
    }

    /// Handle an undelivered result on the worker before releasing the lane.
    pub fn run_with_abandoned_result<T: Send + 'static>(
        &self,
        limit: Duration,
        f: impl FnOnce() -> T + Send + 'static,
        abandoned: impl FnOnce(T) + Send + 'static,
    ) -> Result<T, Late> {
        if self.busy.swap(true, Ordering::SeqCst) {
            return Err(Late::Busy);
        }
        let (tx, rx) = mpsc::sync_channel(0);
        let busy = self.busy.clone();
        let spawned = std::thread::Builder::new()
            .name("writepilot-runtime-app-call".into())
            .spawn(move || {
                if let Err(mpsc::SendError(result)) = tx.send(f()) {
                    abandoned(result);
                    busy.store(false, Ordering::SeqCst);
                }
            });
        if spawned.is_err() {
            self.busy.store(false, Ordering::SeqCst);
            return Err(Late::TimedOut);
        }
        match rx.recv_timeout(limit) {
            Ok(result) => {
                self.busy.store(false, Ordering::SeqCst);
                Ok(result)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Err(Late::TimedOut),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.busy.store(false, Ordering::SeqCst);
                Err(Late::TimedOut)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    #[test]
    fn a_quick_call_gives_its_result() {
        let d = Deadline::new();
        assert_eq!(d.run(Duration::from_secs(5), || 7), Ok(7));
        assert_eq!(d.run(Duration::from_secs(5), || 8), Ok(8), "one at a time, not once");
    }

    #[test]
    fn a_hanging_call_is_left_behind_and_refuses_new_ones_until_it_ends() {
        let d = Deadline::new();
        let (release, wait) = channel::<()>();
        let started = std::time::Instant::now();
        let late = d.run(Duration::from_millis(50), move || {
            let _ = wait.recv();
            1
        });
        assert_eq!(late, Err(Late::TimedOut));
        assert!(started.elapsed() < Duration::from_secs(2), "the caller waited only the deadline");
        assert_eq!(d.run(Duration::from_secs(5), || 2), Err(Late::Busy));
        release.send(()).unwrap();
        // the hanging call ends: calls go through again
        let mut result = Err(Late::Busy);
        for _ in 0..200 {
            result = d.run(Duration::from_secs(5), || 3);
            if result.is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(result, Ok(3));
    }

    #[test]
    fn a_late_result_is_cleaned_up_before_the_call_lane_can_be_reused() {
        let d = Deadline::new();
        let (finish_work, work) = channel::<()>();
        let (started_cleanup, cleanup) = channel();
        let (finish_cleanup, wait) = channel::<()>();
        assert_eq!(
            d.run_with_abandoned_result(
                Duration::from_millis(10),
                move || {
                    work.recv().unwrap();
                    17
                },
                move |result| {
                    started_cleanup.send(result).unwrap();
                    wait.recv().unwrap();
                },
            ),
            Err(Late::TimedOut)
        );
        finish_work.send(()).unwrap();
        assert_eq!(cleanup.recv_timeout(Duration::from_secs(2)), Ok(17));
        assert_eq!(d.run(Duration::from_secs(1), || 9), Err(Late::Busy));
        finish_cleanup.send(()).unwrap();
        for _ in 0..200 {
            if let Ok(result) = d.run(Duration::from_secs(1), || 9) {
                assert_eq!(result, 9);
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the lane remained busy after cleanup");
    }
}
