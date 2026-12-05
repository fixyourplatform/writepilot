//! Temporary capture exclusion restores the actual prior flag on every path.
use std::cell::Cell;

struct Restore<'a> {
    prior: u32,
    dirty: bool,
    set: &'a dyn Fn(u32) -> Result<(), String>,
    flush: &'a dyn Fn() -> Result<(), String>,
    pending: &'a Cell<Option<u32>>,
}

impl Restore<'_> {
    fn restore(&mut self) -> Result<(), String> {
        if !self.dirty { return Ok(()); }
        self.pending.set(Some(self.prior));
        (self.set)(self.prior).map_err(|error| format!("capture affinity restore: {error}"))?;
        (self.flush)().map_err(|error| format!("capture affinity restore flush: {error}"))?;
        self.pending.set(None);
        self.dirty = false;
        Ok(())
    }
}

impl Drop for Restore<'_> {
    fn drop(&mut self) { let _ = self.restore(); }
}

pub(crate) fn with_exclusion<T>(
    prior: u32,
    excluded: u32,
    set: &dyn Fn(u32) -> Result<(), String>,
    flush: &dyn Fn() -> Result<(), String>,
    capture: impl FnOnce() -> Result<T, String>,
    pending: &Cell<Option<u32>>,
) -> Result<T, String> {
    if prior == excluded { return capture(); }
    // Mark dirty before calling the platform: even a failed set gets a best-effort restore.
    let mut restore = Restore { prior,dirty:true,set,flush,pending };
    let captured = (|| { set(excluded)?; flush()?; capture() })();
    let restored = restore.restore();
    drop(restore); // a failed explicit restore gets one final retry before the caller handles failure
    restored.and(captured)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn capture_is_bracketed_by_the_exact_prior_affinity_and_flushes() {
        let calls = RefCell::new(Vec::new());
        let pending = Cell::new(None);
        let result = with_exclusion(1,17,&|flag| { calls.borrow_mut().push(format!("set{flag}")); Ok(()) },
            &|| { calls.borrow_mut().push("flush".into()); Ok(()) },
            || { calls.borrow_mut().push("capture".into()); Ok(23) },&pending);
        assert_eq!(result,Ok(23));
        assert_eq!(*calls.borrow(),["set17","flush","capture","set1","flush"]);
        assert_eq!(pending.get(),None);
    }

    #[test]
    fn already_excluded_capture_never_changes_the_users_flag() {
        let pending = Cell::new(None);
        assert_eq!(with_exclusion(17,17,&|_|panic!("must preserve affinity"),&||panic!("no transition"),||Ok(7),&pending),Ok(7));
    }

    #[test]
    fn capture_error_restores_and_hard_restore_failure_remains_pending() {
        let mode = Cell::new(0);
        let pending = Cell::new(None);
        let result: Result<(),String> = with_exclusion(0,17,&|flag| { mode.set(flag); Ok(()) },&||Ok(()),
            ||Err("capture failed".into()),&pending);
        assert_eq!(result,Err("capture failed".into())); assert_eq!(mode.get(),0); assert_eq!(pending.get(),None);
        let restore_calls = Cell::new(0);
        let result = with_exclusion(1,17,&|flag| {
            if flag == 1 { restore_calls.set(restore_calls.get()+1); Err("restore failed".into()) } else { Ok(()) }
        },&||Ok(()),||Ok(7),&pending);
        assert!(result.is_err()); assert_eq!(restore_calls.get(),2); assert_eq!(pending.get(),Some(1));
    }

    #[test]
    fn unwinding_capture_also_restores_the_actual_prior_flag() {
        let mode = Cell::new(0);
        let pending = Cell::new(None);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _: Result<(),String> = with_exclusion(0,17,&|flag| { mode.set(flag); Ok(()) },&||Ok(()),||panic!("capture panic"),&pending);
        }));
        assert!(result.is_err()); assert_eq!(mode.get(),0); assert_eq!(pending.get(),None);
    }

    #[test]
    fn exclusion_or_first_flush_failure_never_runs_capture_and_restores_prior() {
        for fail_set in [false,true] {
            let mode = Cell::new(1);
            let flushes = Cell::new(0);
            let pending = Cell::new(None);
            let result: Result<(),String> = with_exclusion(1,17,&|flag| {
                mode.set(flag);
                if fail_set && flag == 17 { Err("exclude failed".into()) } else { Ok(()) }
            },&|| {
                flushes.set(flushes.get()+1);
                if !fail_set && flushes.get() == 1 { Err("first flush failed".into()) } else { Ok(()) }
            },||panic!("failed exclusion cannot capture pixels"),&pending);
            assert!(result.is_err()); assert_eq!(mode.get(),1); assert_eq!(pending.get(),None);
        }
    }
}
