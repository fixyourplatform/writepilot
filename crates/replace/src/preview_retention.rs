//! A source word owns the lifetime of a native blank-line reservation.
//! Source text comes from verified UIA snapshots, never from keyboard events.
pub const MAX_SOURCE_CHARS: usize = 16_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordAnchor {
    prefix: String,
    first: char,
}
impl WordAnchor {
    pub fn capture(source: &str) -> Option<Self> {
        if source.chars().count() > MAX_SOURCE_CHARS {
            return None;
        }
        let end = source
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_alphanumeric())?
            .0;
        let word_char = |c: char| writepilot_core::text::is_word_char(c) || c == '’';
        let run_start = source[..end]
            .char_indices()
            .rev()
            .find(|(_, c)| !word_char(*c))
            .map_or(0, |(i, c)| i + c.len_utf8());
        // Opening quotes/standalone marks belong to the preceding prefix;
        // internal straight/curly apostrophes and marks stay in the word.
        let start = run_start
            + source[run_start..]
                .char_indices()
                .find(|(_, c)| c.is_alphanumeric())?
                .0;
        Some(Self {
            prefix: source[..start].into(),
            first: source[start..].chars().next()?,
        })
    }
    pub fn present(&self, source: &str) -> bool {
        source
            .strip_prefix(&self.prefix)
            .is_some_and(|tail| tail.starts_with(self.first))
    }
    /// Only a fresh, observed edit at the source end can rebind an owned tail.
    /// The hook serializes changing keydowns through this check; an empty anchor
    /// cannot disappear and be recreated between two permitted edits.
    pub fn accepts_end_edit(&self, previous: &str, current: &str) -> bool {
        current.chars().count() <= MAX_SOURCE_CHARS
            && (previous.starts_with(current) || current.starts_with(previous))
            && (self.present(current) || current == self.prefix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reservation_survives_typing_stream_changes_and_partial_word_deletion() {
        let anchor = WordAnchor::capture("One previous ").unwrap();
        for source in [
            "One previous ",
            "One previous next phrase",
            "One previous",
            "One previou",
            "One p",
        ] {
            assert!(anchor.present(source), "height must stay for {source:?}");
        }
        for source in [
            "One ",
            "One",
            "Other previous",
            "One replaced",
            "",
            "One \nprevious",
        ] {
            assert!(
                !anchor.present(source),
                "anchor was removed or earlier source changed: {source:?}"
            );
        }
    }
    #[test]
    fn each_snapshot_must_be_an_end_edit_and_the_empty_anchor_cannot_be_recreated() {
        let anchor = WordAnchor::capture("Один пример ").unwrap();
        let mut before = "Один пример ";
        for after in [
            "Один пример x",
            "Один пример ",
            "Один пример",
            "Один приме",
            "Один п",
            "Один ",
        ] {
            assert!(anchor.accepts_end_edit(before, after));
            before = after;
        }
        assert!(!anchor.present(before));
        for after in ["Один другой", "Другой пример", "Один \nпример", "Оди"]
        {
            assert!(!anchor.accepts_end_edit(before, after));
        }
        assert!(WordAnchor::capture(" \n—").is_none());
        assert!(WordAnchor::capture(&"x".repeat(MAX_SOURCE_CHARS + 1)).is_none());
    }
}

/// SendInput accepts an ordered packet prefix. Each owned BMP unit has down/up;
/// an accepted down owns that unit even when its matching up was not admitted.
pub(super) fn admitted_suffix(existing: &str, units: &str, packets: usize) -> String {
    let mut suffix = existing.to_owned();
    suffix.extend(units.chars().take(packets.div_ceil(2)));
    suffix
}

#[cfg(test)]
mod partial_input_tests {
    use super::*;
    #[test]
    fn every_partial_packet_count_owns_only_the_exact_posted_units() {
        let old = "\n\u{a0}";
        let growth = "\n\u{a0}\n\u{a0}";
        for (packets, added) in [
            (0, ""),
            (1, "\n"),
            (2, "\n"),
            (3, "\n\u{a0}"),
            (4, "\n\u{a0}"),
            (5, "\n\u{a0}\n"),
            (8, growth),
        ] {
            assert_eq!(
                admitted_suffix(old, growth, packets),
                format!("{old}{added}")
            );
        }
    }
}

/// Reservation support includes a proven cancellation path for this host.
#[cfg(any(windows, test))]
pub(super) fn supported_qt_root(class: &str) -> bool {
    class == "Qt6112QWindowIcon"
}
#[cfg(test)]
mod qt_support_tests {
    #[test]
    fn unknown_qt_versions_and_popup_roots_keep_the_overlay_fallback() {
        assert!(super::supported_qt_root("Qt6112QWindowIcon"));
        for class in [
            "Qt6120QWindowIcon",
            "Qt6112QWindowPopupSaveBits",
            "QWindowIcon",
            "Qt6112QWindowIcon-other",
            "",
        ] {
            assert!(!super::supported_qt_root(class));
        }
    }
}

#[cfg(any(windows, test))]
static RETIRING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(any(windows, test))]
#[derive(Default)]
pub(super) struct Retirement(std::sync::atomic::AtomicBool);
#[cfg(any(windows, test))]
impl Retirement {
    pub fn begin(&self) {
        use std::sync::atomic::Ordering;
        if !self.0.swap(true, Ordering::AcqRel) {
            RETIRING.fetch_add(1, Ordering::AcqRel);
        }
    }
    /// Only the native owner calls this after proof and release of its hook guard.
    pub fn finished(&self) {
        use std::sync::atomic::Ordering;
        if self.0.swap(false, Ordering::AcqRel) {
            RETIRING.fetch_sub(1, Ordering::AcqRel);
        }
    }
}
#[cfg(any(windows, test))]
pub(super) fn retirement_pending() -> bool {
    RETIRING.load(std::sync::atomic::Ordering::Acquire) != 0
}
#[cfg(test)]
mod retirement_tests {
    #[test]
    fn repeated_stop_does_not_unbalance_quarantine_and_partial_cleanup_keeps_it_closed() {
        let a = super::Retirement::default();
        let b = super::Retirement::default();
        assert!(!super::retirement_pending());
        a.begin();
        a.begin();
        b.begin();
        assert!(super::retirement_pending());
        a.finished();
        a.finished();
        assert!(super::retirement_pending());
        b.finished();
        assert!(!super::retirement_pending());
    }
}

#[cfg(test)]
mod unicode_anchor_tests {
    #[test]
    fn apostrophes_and_combining_marks_keep_the_whole_original_word() {
        for (source, remainder) in [
            ("One don't", "One don"),
            ("One l’esprit", "One l"),
            ("One re\u{301}sume\u{301}", "One r"),
            ("One नमस्ते", "One न"),
        ] {
            let anchor = super::WordAnchor::capture(source).unwrap();
            assert!(
                anchor.present(remainder),
                "whole word still has original letters: {source:?}→{remainder:?}"
            );
            assert!(anchor.accepts_end_edit(source, remainder));
            assert!(!anchor.present("One "));
        }
        let quoted = super::WordAnchor::capture("One 'don't'").unwrap();
        assert!(quoted.present("One 'd"));
        assert!(!quoted.present("One '"));
    }
}

#[cfg(any(windows, test))]
pub(super) fn confirm_accept(outcome: &mut writepilot_hook::AcceptOutcome, exact: bool) {
    use writepilot_hook::{InputError, MutationRisk};
    if outcome.mutation == MutationRisk::None {
        return;
    }
    if exact {
        outcome.mutation = MutationRisk::Confirmed;
    } else {
        outcome.mutation = MutationRisk::Possible;
        if outcome.result.is_ok() {
            outcome.result = Err(InputError::TargetChangedWithDetails(
                "accepted native text was not confirmed by fresh readback".into(),
            ));
        }
    }
}
#[cfg(test)]
mod accept_readback_tests {
    #[test]
    fn exact_readback_confirms_partial_packet_edits_but_never_zero_input_and_retains_the_error() {
        use writepilot_hook::{AcceptOutcome, InputError, MutationRisk};
        let error = InputError::InputPartiallyRejected {
            sent: 3,
            expected: 4,
        };
        let mut partial = AcceptOutcome::sent(Err(error.clone()));
        super::confirm_accept(&mut partial, true);
        assert_eq!(partial.mutation, MutationRisk::Confirmed);
        assert_eq!(partial.result, Err(error));
        let mut none = AcceptOutcome::refused(InputError::InputPartiallyRejected {
            sent: 0,
            expected: 4,
        });
        super::confirm_accept(&mut none, true);
        assert_eq!(none.mutation, MutationRisk::None);
        assert!(none.result.is_err());
        let mut mismatch = AcceptOutcome::sent(Ok(()));
        super::confirm_accept(&mut mismatch, false);
        assert_eq!(mismatch.mutation, MutationRisk::Possible);
        assert!(mismatch.result.is_err());
        let mut normal = AcceptOutcome::sent(Ok(()));
        super::confirm_accept(&mut normal, true);
        assert_eq!(normal.mutation, MutationRisk::Confirmed);
        assert_eq!(normal.result, Ok(()));
    }
}

#[cfg(any(windows,test))]
pub(super) fn window_pattern_absent(hresult:i32,present:bool)->bool {hresult==0 && !present}
#[cfg(test)]
mod window_pattern_absence_tests {
    #[test]
    fn only_success_with_a_null_pattern_proves_absence_not_default_false_or_unknown_failure(){
        assert!(super::window_pattern_absent(0,false),"a successful null pattern must retain its COM meaning");
        for hresult in [1,0x8000_4002u32 as i32,0x8000_4005u32 as i32,0x8004_0204u32 as i32,0x8007_05b4u32 as i32] {
            assert!(!super::window_pattern_absent(hresult,false));
            assert!(!super::window_pattern_absent(hresult,true));
        }
        assert!(!super::window_pattern_absent(0,true));
    }
}

#[cfg(any(windows,test))]
#[derive(Debug,Clone,PartialEq,Eq)]
pub(super) struct ForeignFocusWitness {
    pub id:Vec<i32>,pub pid:u32,pub focused:bool,
    pub root_id:Vec<i32>,pub root:isize,pub root_pid:u32,
}
#[cfg(any(windows,test))]
pub(super) fn foreign_focus_allowed(source:&[i32],pid:u32,root:isize,focus:&ForeignFocusWitness)->bool {
    !source.is_empty() && source.len()<=64 && pid!=0 && root!=0
        && !focus.id.is_empty() && focus.id.len()<=64 && focus.id!=source
        && focus.pid==pid && focus.focused && focus.root==root && focus.root_pid==pid
        && !focus.root_id.is_empty() && focus.root_id.len()<=64
}
#[cfg(any(windows,test))]
pub(super) fn foreign_focus_unchanged(source:&[i32],pid:u32,root:isize,before:&ForeignFocusWitness,after:&ForeignFocusWitness)->bool {
    before==after && foreign_focus_allowed(source,pid,root,before)
}
#[cfg(test)]
mod foreign_focus_tests {
    use super::*;
    #[test]
    fn recovery_proves_a_stable_foreign_control_without_assuming_it_is_a_source_text_field(){
        let source=[42,100,1];
        // The witness has no role/name/rectangle. It can describe a focused
        // button or an Edit elsewhere in the same retained source root.
        let known=ForeignFocusWitness{id:vec![42,100,2],pid:20,focused:true,root_id:vec![42,100],root:100,root_pid:20};
        assert!(foreign_focus_unchanged(&source,20,100,&known,&known),"an attested foreign control must not require the source text role/rectangle");
        let mut negatives=vec![];
        for id in [vec![],source.to_vec(),vec![1;65]] {let mut w=known.clone();w.id=id;negatives.push(w);}
        for root_id in [vec![],vec![1;65]] {let mut w=known.clone();w.root_id=root_id;negatives.push(w);}
        let mut w=known.clone();w.pid=21;negatives.push(w);
        let mut w=known.clone();w.focused=false;negatives.push(w);
        let mut w=known.clone();w.root=101;negatives.push(w);
        let mut w=known.clone();w.root_pid=21;negatives.push(w);
        for invalid in negatives {assert!(!foreign_focus_unchanged(&source,20,100,&invalid,&invalid));}
        let mut moved=known.clone();moved.id.push(3);
        assert!(!foreign_focus_unchanged(&source,20,100,&known,&moved));
        let mut replaced_root=known.clone();replaced_root.root_id.push(3);
        assert!(!foreign_focus_unchanged(&source,20,100,&known,&replaced_root));
    }
}
