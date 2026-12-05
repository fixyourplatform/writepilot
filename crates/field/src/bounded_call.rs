//! A timed-out native provider must not create another detached worker on every field read.
use std::{sync::{Arc, mpsc, atomic::{AtomicBool, Ordering}}, thread, time::Duration};

#[derive(Default)]
pub(crate) struct BoundedCall(Arc<AtomicBool>);

struct Permit(Arc<AtomicBool>);
impl Drop for Permit {
    fn drop(&mut self) { self.0.store(false, Ordering::Release); }
}

impl BoundedCall {
    pub(crate) fn run<T: Send + 'static>(&self, name: &str, timeout: Duration,
        operation: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        if self.0.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() { return None; }
        let permit = Permit(self.0.clone());
        let (tx, rx) = mpsc::channel();
        // The closure owns its slot even after the caller's deadline. A failed
        // spawn drops the closure/permit; a hung callback retains it until exit.
        thread::Builder::new().name(name.into()).spawn(move || {
            let _permit = permit;
            let _ = tx.send(operation());
        }).ok()?;
        rx.recv_timeout(timeout).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::{Arc, atomic::{AtomicUsize, Ordering}}, time::Instant};

    #[test]
    fn a_timed_out_callback_keeps_the_single_slot_until_it_really_exits() {
        let worker = BoundedCall::default();
        let count = Arc::new(AtomicUsize::new(0));
        let (entered, ready) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let started = count.clone();
        assert_eq!(worker.run("blocked-provider", Duration::from_millis(1), move || {
            started.fetch_add(1, Ordering::SeqCst);
            entered.send(()).unwrap();
            let _ = blocked.recv();
            1
        }), None);
        ready.recv_timeout(Duration::from_secs(1)).unwrap();
        for _ in 0..64 {
            let count = count.clone();
            assert_eq!(worker.run("must-not-spawn", Duration::from_millis(50), move || {
                count.fetch_add(1, Ordering::SeqCst); 2
            }), None);
        }
        assert_eq!(count.load(Ordering::SeqCst), 1);
        release.send(()).unwrap();
        let until = Instant::now() + Duration::from_secs(1);
        while worker.run("recovered-provider", Duration::from_millis(50), || 3) != Some(3) {
            assert!(Instant::now() < until, "the exited callback did not release its slot");
            thread::sleep(Duration::from_millis(1));
        }
    }
}
