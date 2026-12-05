//! Pixels are readable only after the selected DIB, copy, every privacy mask and flush succeed.

pub(crate) fn complete<T>(
    selected: bool,
    copy: impl FnOnce() -> bool,
    mask_count: usize,
    mut mask: impl FnMut(usize) -> bool,
    flush: impl FnOnce() -> bool,
    pixels: impl FnOnce() -> T,
) -> Option<T> {
    if !selected { return None; }
    let copied = copy();
    let masked = copied && (0..mask_count).all(&mut mask);
    // Flush even a rejected copy/mask before its selected bitmap is released.
    let flushed = flush();
    (copied && masked && flushed).then(pixels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn failed_selection_copy_mask_or_flush_never_reads_pixels() {
        let mut violations = Vec::new();
        for failure in ["select", "copy", "first-mask", "second-mask", "flush"] {
            let reads = Cell::new(0);
            let copies = Cell::new(0);
            let masks = Cell::new(0);
            let flushes = Cell::new(0);
            let output = complete(failure != "select", || {
                copies.set(copies.get() + 1); failure != "copy"
            }, 2, |index| {
                masks.set(masks.get() + 1);
                !((index == 0 && failure == "first-mask") || (index == 1 && failure == "second-mask"))
            }, || {
                flushes.set(flushes.get() + 1); failure != "flush"
            }, || { reads.set(reads.get() + 1); "private synthetic pixels" });
            let mut guarded = output.is_none() && reads.get() == 0;
            if failure == "select" {
                guarded &= (copies.get(), masks.get(), flushes.get()) == (0, 0, 0);
            } else {
                guarded &= flushes.get() == 1; // Drain queued work before dropping GDI objects.
            }
            if !guarded { violations.push(failure); }
        }
        assert!(violations.is_empty(), "failed proof still reached pixels or skipped required flush: {violations:?}");
    }

    #[test]
    fn successful_copy_with_all_masks_and_flush_reads_pixels_once() {
        let masks = Cell::new(0);
        let reads = Cell::new(0);
        assert_eq!(complete(true, || true, 2, |_| {
            masks.set(masks.get() + 1); true
        }, || { assert_eq!(masks.get(), 2); true }, || {
            reads.set(reads.get() + 1); 7
        }), Some(7));
        assert_eq!(reads.get(), 1);
    }
}
