//! A legacy value needs its own explicit focused-text proof when UIA is unavailable.

#[derive(Clone, Copy, Default)]
pub(super) struct TextProof {
    pub bound: bool,
    pub text_role: bool,
    pub focused: bool,
    pub protected: bool,
    pub read_only: bool,
    pub invisible: bool,
    pub unavailable: bool,
}

pub(super) fn read_value<T>(uia_password: Option<bool>, proof: Option<TextProof>, read: impl FnOnce() -> Option<T>) -> Option<T> {
    if uia_password == Some(true) { return None; }
    let proof = proof?;
    if !proof.bound || !proof.text_role || !proof.focused || proof.protected
        || proof.read_only || proof.invisible || proof.unavailable { return None; }
    read()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn value_callback_needs_a_bound_focused_unprotected_text_proof() {
        let valid = TextProof { bound: true, text_role: true, focused: true, ..TextProof::default() };
        for proof in [None, Some(TextProof { protected: true, ..valid }),
            Some(TextProof { bound: false, ..valid }), Some(TextProof { text_role: false, ..valid }),
            Some(TextProof { focused: false, ..valid }), Some(TextProof { read_only: true, ..valid }),
            Some(TextProof { invisible: true, ..valid }), Some(TextProof { unavailable: true, ..valid })] {
            let calls = Cell::new(0);
            assert_eq!(read_value(None, proof, || { calls.set(calls.get() + 1); Some("synthetic") }), None);
            assert_eq!(calls.get(), 0);
        }
        let calls = Cell::new(0);
        assert_eq!(read_value(Some(true), Some(valid), || { calls.set(calls.get() + 1); Some("synthetic") }), None);
        assert_eq!(calls.get(), 0);
        for uia in [None, Some(false)] {
            assert_eq!(read_value(uia, Some(valid), || { calls.set(calls.get() + 1); Some("legacy") }), Some("legacy"));
        }
        assert_eq!(calls.get(), 2, "a valid independent legacy proof preserves support");
    }
}
