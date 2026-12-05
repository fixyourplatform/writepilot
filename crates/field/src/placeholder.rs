//! Bounded browser placeholder evidence. Raw UIA text can include CSS generated
//! content even though the editable ProseMirror document is empty.

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct BoxOnScreen {
    pub left: f64,
    pub top: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Leaf {
    pub class_name: String,
    pub text: String,
    pub bounds: Vec<BoxOnScreen>,
    pub is_text: bool,
    pub has_children: bool,
    pub flow: Option<i32>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Evidence {
    pub editor_class: String,
    /// The raw paragraph's native empty-only composer decoration; None is unknown.
    pub decoration_class: Option<String>,
    pub document: String,
    pub collapsed_selection: bool,
    /// None means the complete bounded tree could not be established.
    pub leaves: Option<Vec<Leaf>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NormalizedContext {
    pub before: String,
    pub after: String,
    pub readable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Probe {
    NoMarker,
    ProvenEmpty,
    /// The native empty-only marker was observed, but its complete snapshot
    /// could not be validated. Raw generated text is not writing in that state.
    UntrustedKnownMarker,
}

pub(super) fn supports_editor(editor_class: &str) -> bool {
    quill_empty_marker(editor_class)
        || editor_class
            .split_ascii_whitespace()
            .any(|part| part == "ProseMirror")
}

pub(super) fn quill_empty_marker(editor_class: &str) -> bool {
    let has = |token| editor_class.split_ascii_whitespace().any(|part| part == token);
    has("ql-editor") && has("ql-blank")
}

pub(super) fn has_native_empty_decoration(classes: &str) -> bool {
    let has = |required| {
        classes
            .split_ascii_whitespace()
            .any(|class| class == required)
    };
    has("placeholder") && has("before:composer-placeholder")
}

fn finite_box(value: BoxOnScreen) -> bool {
    [value.left, value.top, value.width, value.height]
        .into_iter()
        .all(f64::is_finite)
        && value.width > 0.0
        && value.height > 0.0
        && (value.left + value.width).is_finite()
        && (value.top + value.height).is_finite()
}

fn candidate_text(document: &str) -> Option<&str> {
    let text = document.strip_suffix('\n')?;
    (!text.trim().is_empty()
        && !text.contains(['\r', '\n'])
        && super::utf16_len(text) <= super::MAX_LINE_BEFORE_UTF16)
        .then_some(text)
}

/// Reject ordinary input before any additional browser/provider queries.
pub(super) fn candidate_document(before: &str, after: &str) -> Option<String> {
    if super::utf16_len(before).checked_add(super::utf16_len(after))?
        > super::MAX_LINE_BEFORE_UTF16 + 1
    {
        return None;
    }
    let document = format!("{before}{after}");
    candidate_text(&document)?;
    Some(document)
}

/// CSS generated text precedes ProseMirror's empty-paragraph BR in the
/// accessibility text, but does not advance that BR's inline position. Actual
/// text, including text before an otherwise invisible atom, advances it.
fn proven_browser_placeholder(proof: &Evidence) -> bool {
    let Some(text) = candidate_text(&proof.document) else {
        return false;
    };
    if !proof
        .editor_class
        .split_ascii_whitespace()
        .any(|class| class == "ProseMirror")
        || !proof.collapsed_selection
        || !proof
            .decoration_class
            .as_deref()
            .is_some_and(has_native_empty_decoration)
    {
        return false;
    }
    let Some(leaves) = proof.leaves.as_deref() else {
        return false;
    };
    let [label, line_break] = leaves else {
        return false;
    };
    if !label.is_text
        || !line_break.is_text
        || label.has_children
        || line_break.has_children
        || !label.class_name.is_empty()
        || line_break.class_name != "ProseMirror-trailingBreak"
        || label.text != text
        || line_break.text != "\n"
        || label.flow != Some(0)
        || line_break.flow != Some(0)
    {
        return false;
    }
    let ([label_box], [break_box]) = (label.bounds.as_slice(), line_break.bounds.as_slice()) else {
        return false;
    };
    finite_box(*label_box)
        && finite_box(*break_box)
        && break_box.width < label_box.width
        && label_box.left == break_box.left
        && label_box.top == break_box.top
        && label_box.height == break_box.height
}

/// Called only after observing the native marker. Losing a later UIA query or
/// revalidation must not turn the already identified ghost back into writing.
pub(super) fn known_marker_probe(before: &str, after: &str, evidence: Option<&Evidence>) -> Probe {
    if evidence.is_some_and(|proof| {
        proof.document.strip_prefix(before) == Some(after) && proven_browser_placeholder(proof)
    }) {
        Probe::ProvenEmpty
    } else {
        Probe::UntrustedKnownMarker
    }
}

/// No marker preserves the ordinary name-only policy; a known but untrusted
/// marker retains bytes for diagnostics/recovery without granting text access.
pub(super) fn normalize_context(
    before: String,
    after: String,
    name_only_empty: bool,
    browser: Probe,
) -> NormalizedContext {
    if browser == Probe::UntrustedKnownMarker {
        return NormalizedContext {
            before,
            after,
            readable: false,
        };
    }
    let (before, after) = if name_only_empty || browser == Probe::ProvenEmpty {
        (String::new(), String::new())
    } else {
        (before, after)
    };
    NormalizedContext {
        before,
        after,
        readable: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quill_empty_marker_is_a_provider_capability_in_any_application() {
        assert!(supports_editor("ql-editor ql-blank textarea"));
        assert!(supports_editor("ql-editor ql-blank"));
        assert!(!supports_editor("ql-editor textarea"));
        assert!(!supports_editor("ql-editor ql-blank-other"));
    }

    fn normalize_text(
        before: String,
        after: String,
        name_only_empty: bool,
        browser: Option<&Evidence>,
    ) -> (String, String) {
        let normalized = normalize_evidence(before, after, name_only_empty, browser);
        (normalized.before, normalized.after)
    }

    fn normalize_evidence(
        before: String,
        after: String,
        name_only_empty: bool,
        browser: Option<&Evidence>,
    ) -> NormalizedContext {
        let known_marker = browser.is_some_and(|proof| {
            proof
                .decoration_class
                .as_deref()
                .is_some_and(has_native_empty_decoration)
        });
        let probe = if known_marker {
            known_marker_probe(&before, &after, browser)
        } else {
            Probe::NoMarker
        };
        normalize_context(before, after, name_only_empty, probe)
    }

    fn native() -> Evidence {
        Evidence {
            editor_class: "ProseMirror ProseMirror-focused".into(),
            decoration_class: Some("placeholder before:composer-placeholder".into()),
            document: "Ask a follow-up\n".into(),
            collapsed_selection: true,
            leaves: Some(vec![
                Leaf {
                    class_name: String::new(),
                    text: "Ask a follow-up".into(),
                    bounds: vec![BoxOnScreen {
                        left: 1277.0,
                        top: 1631.0,
                        width: 238.0,
                        height: 42.0,
                    }],
                    is_text: true,
                    has_children: false,
                    flow: Some(0),
                },
                Leaf {
                    class_name: "ProseMirror-trailingBreak".into(),
                    text: "\n".into(),
                    bounds: vec![BoxOnScreen {
                        left: 1277.0,
                        top: 1631.0,
                        width: 1.0,
                        height: 42.0,
                    }],
                    is_text: true,
                    has_children: false,
                    flow: Some(0),
                },
            ]),
        }
    }

    fn retained(proof: &Evidence) {
        let (before, after) = proof
            .document
            .strip_suffix('\n')
            .map_or((proof.document.as_str(), ""), |before| (before, "\n"));
        assert_eq!(
            normalize_text(before.into(), after.into(), false, Some(proof)),
            (before.into(), after.into()),
        );
    }

    #[test]
    fn css_placeholder_with_a_returned_nonempty_value_has_no_editable_context() {
        let proof = native();
        for (before, after) in [("", "Ask a follow-up\n"), ("Ask a follow-up", "\n")] {
            assert_eq!(
                normalize_text(before.into(), after.into(), false, Some(&proof)),
                (String::new(), String::new())
            );
        }
    }

    #[test]
    fn native_next_prompt_does_not_need_to_equal_the_accessible_name() {
        let mut proof = native();
        let prompt = "Check the second case using a synthetic field";
        proof.document = format!("{prompt}\n");
        proof.leaves.as_mut().unwrap()[0].text = prompt.into();
        proof.leaves.as_mut().unwrap()[0].bounds = vec![BoxOnScreen {
            left: 133.0,
            top: 591.0,
            width: 714.0,
            height: 49.0,
        }];
        proof.leaves.as_mut().unwrap()[1].bounds = vec![BoxOnScreen {
            left: 133.0,
            top: 591.0,
            width: 1.0,
            height: 49.0,
        }];
        assert_eq!(
            normalize_text(prompt.into(), "\n".into(), false, Some(&proof)),
            (String::new(), String::new())
        );
        // Evidence has no accessible-name or ValuePattern input: either can
        // describe the default label rather than this generated next prompt.
    }

    #[test]
    fn an_empty_only_native_decoration_must_be_proven_in_the_raw_tree() {
        for classes in [
            None,
            Some("placeholder"),
            Some("before:composer-placeholder"),
            Some("notplaceholder before:composer-placeholder"),
            Some("placeholder before:composer-placeholder-ish"),
        ] {
            let mut proof = native();
            proof.decoration_class = classes.map(str::to_owned);
            retained(&proof);
        }
    }

    #[test]
    fn prosemirror_composer_can_be_probed_in_any_executable() {
        let proof = native();
        assert!(supports_editor(&proof.editor_class));
        assert_eq!(
            known_marker_probe("Ask a follow-up", "\n", Some(&proof)),
            Probe::ProvenEmpty
        );
        for class in ["NotProseMirror", "ProseMirror-focused", "", "prosemirror"] {
            assert!(!supports_editor(class));
        }
    }

    #[test]
    fn prosemirror_without_the_composer_decoration_preserves_document_text() {
        let mut proof = native();
        proof.decoration_class = None;
        assert!(supports_editor(&proof.editor_class));
        assert_eq!(
            normalize_evidence("Ask a follow-up".into(), "\n".into(), false, Some(&proof)),
            NormalizedContext {
                before: "Ask a follow-up".into(),
                after: "\n".into(),
                readable: true,
            }
        );
    }

    #[test]
    fn typed_label_with_an_empty_atom_and_trailing_hack_keeps_its_real_text() {
        let mut proof = native();
        proof.leaves.as_mut().unwrap()[1].bounds[0].left = 1515.0;
        retained(&proof);
    }

    #[test]
    fn native_rtl_runs_in_an_ltr_paragraph_do_not_look_like_generated_text() {
        // Actual Windows Edge UIA: FlowDirections is paragraph LTR=0 even for
        // pure Hebrew/Arabic. Their trailing BR is at the text END; mixed runs
        // instead return multiple boxes. Neither may be normalized as empty.
        let rect = |left, top, width, height| BoxOnScreen {
            left,
            top,
            width,
            height,
        };
        for (text, boxes, line_break) in [
            (
                "כתוב משהו נוסף",
                vec![rect(133.0, 1383.0, 252.0, 49.0)],
                rect(385.0, 1383.0, 1.0, 49.0),
            ),
            (
                "اكتب شيئًا آخر",
                vec![rect(133.0, 1561.0, 200.0, 49.0)],
                rect(333.0, 1561.0, 1.0, 49.0),
            ),
            (
                "Ask בקשה נוספת",
                vec![
                    rect(133.0, 1739.0, 66.0, 49.0),
                    rect(199.0, 1739.0, 205.0, 49.0),
                ],
                rect(403.0, 1739.0, 1.0, 49.0),
            ),
            (
                "בקשה נוספת Ask",
                vec![
                    rect(133.0, 1917.0, 204.0, 48.0),
                    rect(336.0, 1917.0, 67.0, 48.0),
                ],
                rect(403.0, 1917.0, 1.0, 48.0),
            ),
        ] {
            let mut proof = native();
            proof.document = format!("{text}\n");
            let label = &mut proof.leaves.as_mut().unwrap()[0];
            label.text = text.into();
            label.bounds = boxes;
            proof.leaves.as_mut().unwrap()[1].bounds = vec![line_break];
            retained(&proof);
        }
    }

    #[test]
    fn a_native_rtl_placeholder_is_outside_the_proven_ltr_compatibility_scope() {
        let mut proof = native();
        proof.document = "כתוב משהו נוסף\n".into();
        proof.leaves.as_mut().unwrap()[0].text = "כתוב משהו נוסף".into();
        proof.leaves.as_mut().unwrap()[0].flow = Some(1);
        proof.leaves.as_mut().unwrap()[1].flow = Some(1);
        proof.leaves.as_mut().unwrap()[0].bounds = vec![BoxOnScreen {
            left: 2821.0,
            top: 2094.0,
            width: 253.0,
            height: 49.0,
        }];
        proof.leaves.as_mut().unwrap()[1].bounds = vec![BoxOnScreen {
            left: 3074.0,
            top: 2094.0,
            width: 1.0,
            height: 49.0,
        }];
        retained(&proof);
    }

    #[test]
    fn typed_label_and_real_line_breaks_are_not_empty() {
        let mut proof = native();
        proof.document = "Ask a follow-up\n\n".into();
        retained(&proof);
        proof = native();
        proof.leaves.as_mut().unwrap()[0].text.push('\n');
        retained(&proof);
        proof = native();
        let actual_break = proof.leaves.as_ref().unwrap()[1].clone();
        proof.leaves.as_mut().unwrap().insert(1, actual_break);
        retained(&proof);
        proof = native();
        proof.leaves.as_mut().unwrap().pop();
        retained(&proof);
    }

    #[test]
    fn unknown_scope_tree_direction_selection_or_geometry_never_discards_text() {
        let mut examples = Vec::new();
        let mut p = native();
        p.editor_class = "NotProseMirror".into();
        examples.push(p);
        let mut p = native();
        p.collapsed_selection = false;
        examples.push(p);
        let mut p = native();
        p.document = "\n".into();
        examples.push(p);
        let mut p = native();
        p.leaves.as_mut().unwrap()[0].text.push('x');
        examples.push(p);
        let mut p = native();
        p.document.push('x');
        examples.push(p);
        let mut p = native();
        p.leaves = None;
        examples.push(p);
        for flow in [None, Some(1), Some(2), Some(4)] {
            let mut p = native();
            p.leaves.as_mut().unwrap()[0].flow = flow;
            examples.push(p);
            let mut p = native();
            p.leaves.as_mut().unwrap()[1].flow = flow;
            examples.push(p);
        }
        let mut p = native();
        p.leaves.as_mut().unwrap()[0].has_children = true;
        examples.push(p);
        let mut p = native();
        p.leaves.as_mut().unwrap()[0].is_text = false;
        examples.push(p);
        let mut p = native();
        p.leaves.as_mut().unwrap()[1].class_name.clear();
        examples.push(p);
        for left in [1276.0, 1278.0, 1515.0, f64::NAN, f64::INFINITY] {
            let mut p = native();
            p.leaves.as_mut().unwrap()[1].bounds[0].left = left;
            examples.push(p);
        }
        let mut p = native();
        p.leaves.as_mut().unwrap()[1].bounds[0].top += 1.0;
        examples.push(p);
        let mut p = native();
        p.leaves.as_mut().unwrap()[1].bounds[0].height = 0.0;
        examples.push(p);
        let mut p = native();
        let first = p.leaves.as_ref().unwrap()[0].bounds[0];
        p.leaves.as_mut().unwrap()[0].bounds.push(first);
        examples.push(p);
        let mut p = native();
        let text = "x".repeat(super::super::MAX_LINE_BEFORE_UTF16 + 1);
        p.document = format!("{text}\n");
        p.leaves.as_mut().unwrap()[0].text = text;
        examples.push(p);
        for p in examples {
            retained(&p);
        }
    }

    #[test]
    fn prior_name_only_behavior_and_ordinary_context_are_preserved() {
        assert_eq!(
            normalize_text("label".into(), "".into(), true, None),
            (String::new(), String::new())
        );
        assert_eq!(
            normalize_text("ordinary".into(), " document".into(), false, None),
            ("ordinary".into(), " document".into())
        );
        let proof = native();
        assert_eq!(
            normalize_text(
                "different user input".into(),
                "".into(),
                false,
                Some(&proof)
            ),
            ("different user input".into(), "".into())
        );
    }

    #[test]
    fn ordinary_context_does_not_request_a_browser_tree_probe() {
        for (before, after) in [
            ("real writing", ""),
            ("", ""),
            ("\n", ""),
            ("real", "\n\n"),
            ("real\n", "more\n"),
        ] {
            assert!(candidate_document(before, after).is_none());
        }
        assert_eq!(
            candidate_document("", "native prompt\n").as_deref(),
            Some("native prompt\n")
        );
        assert_eq!(
            candidate_document("native prompt", "\n").as_deref(),
            Some("native prompt\n")
        );
    }
    #[test]
    fn a_known_native_marker_with_failed_proof_never_exposes_raw_ghost_as_readable() {
        let mut proof = native();
        proof.leaves.as_mut().unwrap()[0].flow = None;
        let result = normalize_evidence("Ask a follow-up".into(), "\n".into(), false, Some(&proof));
        assert_eq!(
            (result.before.as_str(), result.after.as_str()),
            ("Ask a follow-up", "\n")
        );
        assert!(
            !result.readable,
            "known placeholder uncertainty cannot become an eligible writing prefix"
        );
    }

    #[test]
    fn failure_after_observing_the_marker_is_unreadable_even_without_an_evidence_snapshot() {
        let probe = known_marker_probe("Ask a follow-up", "\n", None);
        assert_eq!(probe, Probe::UntrustedKnownMarker);
        for name_only_empty in [false, true] {
            let context = normalize_context(
                "Ask a follow-up".into(),
                "\n".into(),
                name_only_empty,
                probe,
            );
            assert!(!context.readable);
            assert_eq!(context.before, "Ask a follow-up");
            assert_eq!(context.after, "\n");
        }
        // A real document without the native marker still has ordinary access,
        // even when its words and trailing BR resemble the native label.
        let context = normalize_context(
            "Ask a follow-up".into(),
            "\n".into(),
            false,
            Probe::NoMarker,
        );
        assert!(context.readable);
        assert_eq!(context.before, "Ask a follow-up");
        assert_eq!(context.after, "\n");
    }

    fn ghost_field(probe: Probe) -> writepilot_core::suggest::Field {
        let text = "Check the second case using a synthetic input field";
        let normalized = normalize_context(text.into(), "\n".into(), false, probe);
        let mut field = writepilot_core::suggest::Field::text(
            "ChatGPT.exe",
            1,
            &normalized.before,
            &normalized.after,
        );
        field.readable = normalized.readable;
        field
    }

    #[test]
    fn unreadable_generated_text_cannot_request_or_show_even_with_ocr_force_or_a_late_reply() {
        use writepilot_core::{
            keys::Command,
            suggest::{Effect, Reply, Settings, Silence, Suggester},
        };
        let eligible = ghost_field(Probe::NoMarker);
        let untrusted = ghost_field(Probe::UntrustedKnownMarker);
        let blocked = |effects: Vec<Effect>| {
            assert!(
                !effects.iter().any(|effect| matches!(
                    effect,
                    Effect::Request { .. }
                        | Effect::Show { .. }
                        | Effect::ShowFix { .. }
                        | Effect::ShowList(_)
                        | Effect::RequestAlts { .. }
                        | Effect::RequestSynonyms { .. }
                )),
                "unexpected suggestion effects: {effects:?}"
            );
        };
        let mut logic = Suggester::new(Settings::default());
        blocked(logic.on_field(untrusted.clone(), 0));
        blocked(logic.on_screen("ChatGPT.exe", None, 1, "Synthetic OCR screen context", 10));
        blocked(logic.on_command(Command::Force, 20));
        blocked(logic.tick(1000));
        assert_eq!(logic.silence(), Some(Silence::NoAccess));
        assert_eq!(logic.visible(), None);

        // Exercise a real outstanding request, rather than an unknown ticket.
        let mut logic = Suggester::new(Settings::default());
        let mut effects = logic.on_field(eligible, 0);
        effects.extend(logic.on_command(Command::Force, 10));
        let ticket = effects
            .iter()
            .rev()
            .find_map(|effect| match effect {
                Effect::Request { ticket, .. } => Some(*ticket),
                _ => None,
            })
            .expect("the same actual words without a native marker remain eligible");
        blocked(logic.on_field(untrusted, 20));
        blocked(logic.on_screen("ChatGPT.exe", None, 1, "Synthetic OCR screen context", 30));
        blocked(logic.on_reply(
            Reply::Word {
                ticket,
                text: " again".into(),
            },
            40,
        ));
        blocked(logic.on_command(Command::Force, 50));
        assert_eq!(logic.visible(), None);
    }

    #[test]
    fn unreadable_generated_text_is_never_recorded_when_recording_every_visit_is_enabled() {
        use writepilot_core::{personal::record::Recorder, suggest::Settings};
        let settings = Settings {
            record: true,
            record_unaccepted: true,
            ..Settings::default()
        };
        for probe in [
            Probe::UntrustedKnownMarker,
            Probe::ProvenEmpty,
            Probe::NoMarker,
        ] {
            let mut recorder = Recorder::new();
            let field = ghost_field(probe);
            assert!(recorder.on_field(&field, &settings).is_none());
            let sample = recorder.on_focus_lost(&settings);
            assert_eq!(
                sample.is_some(),
                probe == Probe::NoMarker,
                "the readable control exceeds minimum words and characters"
            );
            if let Some(sample) = sample {
                assert_eq!(sample.text, format!("{}{}", field.before, field.after));
            }
        }
    }
}
