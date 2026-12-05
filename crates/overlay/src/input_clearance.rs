//! A one-shot acknowledgement that old suggestion pixels have left the composed desktop.
//! This is a precondition for host input, separate from a visible suggestion presentation.

use std::sync::{Arc, atomic::{AtomicU8, Ordering}};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum InputClearanceStatus { Pending, Cleared, Failed }

#[derive(Clone)]
pub struct InputClearance { state: Arc<AtomicU8> }

impl std::fmt::Debug for InputClearance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputClearance").field("status", &self.status()).finish()
    }
}

impl PartialEq for InputClearance {
    fn eq(&self, other: &Self) -> bool { Arc::ptr_eq(&self.state,&other.state) }
}
impl Eq for InputClearance {}

impl InputClearance {
    pub fn pending() -> Self { Self { state: Arc::new(AtomicU8::new(InputClearanceStatus::Pending as u8)) } }

    pub fn status(&self) -> InputClearanceStatus {
        match self.state.load(Ordering::Acquire) {
            0 => InputClearanceStatus::Pending,
            1 => InputClearanceStatus::Cleared,
            _ => InputClearanceStatus::Failed,
        }
    }

    /// The producer completes once. Production calls true only after hiding and DwmFlush;
    /// consumers poll status without blocking the runtime or keyboard hook.
    pub fn complete(&self, cleared: bool) {
        let terminal = if cleared { InputClearanceStatus::Cleared } else { InputClearanceStatus::Failed };
        let _ = self.state.compare_exchange(InputClearanceStatus::Pending as u8,terminal as u8,Ordering::AcqRel,Ordering::Acquire);
    }

    pub fn fail(&self) { self.complete(false); }
}

/// Ownership travels with the queued command. A dead channel, shutdown or dropped
/// unexecuted command fails its receipt instead of leaving a permanent Pending.
#[cfg(any(windows, test))]
pub(crate) struct ClearInputCommand(pub InputClearance);

#[cfg(any(windows, test))]
impl Drop for ClearInputCommand {
    fn drop(&mut self) { self.0.fail(); }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn success_is_one_shot_and_a_late_completion_cannot_revive_failure() {
        let receipt = InputClearance::pending();
        assert_eq!(receipt.status(),InputClearanceStatus::Pending);
        receipt.fail(); receipt.complete(true);
        assert_eq!(receipt.status(),InputClearanceStatus::Failed);
        let success = InputClearance::pending(); success.complete(true); success.fail();
        assert_eq!(success.status(),InputClearanceStatus::Cleared);
        assert_eq!(success,success.clone()); assert_ne!(success,InputClearance::pending());
    }
    #[test]
    fn dropping_an_unexecuted_command_fails_its_cloned_receipt() {
        let receipt = InputClearance::pending();
        drop(ClearInputCommand(receipt.clone()));
        assert_eq!(receipt.status(),InputClearanceStatus::Failed);
        let completed = InputClearance::pending();
        let command = ClearInputCommand(completed.clone()); command.0.complete(true); drop(command);
        assert_eq!(completed.status(),InputClearanceStatus::Cleared);
    }
    #[test]
    fn a_closed_command_channel_fails_the_receipt() {
        let receipt = InputClearance::pending();
        let (tx,rx) = std::sync::mpsc::channel();
        drop(rx);
        assert!(tx.send(ClearInputCommand(receipt.clone())).is_err());
        assert_eq!(receipt.status(),InputClearanceStatus::Failed);
    }
}
