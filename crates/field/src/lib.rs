use std::{
    sync::{Mutex, mpsc::{self, Receiver, Sender}},
    thread,
    time::{Duration, Instant},
};

pub use writepilot_core::suggest::{Field, RewriteAccess};
mod source_lease;
pub use source_lease::SourceLease;

#[cfg(any(windows, test))]
mod console_identity;
#[cfg(any(windows, test))]
mod placeholder;
#[cfg(any(windows, test))]
mod bounded_call;
#[cfg(any(windows, test))]
mod msaa_guard;
#[cfg(windows)]
pub use console_identity::helper_from_args as console_identity_helper_from_args;

#[cfg(any(windows, test))]
fn protected_field(password: Option<bool>, unsupported: bool, verified_console: bool) -> bool {
    password.unwrap_or(!(unsupported && verified_console))
}

#[cfg(any(windows, test))]
const MAX_LINE_BEFORE_UTF16: usize = 2_048;

#[cfg(any(windows, test))]
const MAX_SELECTED_UTF16: usize = 256;
#[cfg(any(windows, test))]
const MAX_ELEMENT_METADATA_CHARS: usize = 128;

#[cfg(any(windows, test))]
fn selection_for_suggestions(selected: &str) -> Option<String> {
    (utf16_len(selected) <= MAX_SELECTED_UTF16
        && writepilot_core::labs::selection_fits(selected))
    .then(|| selected.to_owned())
}

#[cfg(any(windows, test))]
fn bounded_element_metadata(value: &str) -> String {
    value
        .chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_ELEMENT_METADATA_CHARS)
        .collect()
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EditSignals {
    single_line: Option<bool>,
    search: bool,
}

#[cfg(any(windows, test))]
const UIA_EDIT: i32 = 50004;
#[cfg(any(windows, test))]
const UIA_DOCUMENT: i32 = 50030;

#[cfg(any(windows, test))]
fn edit_signals(
    framework_id: &str,
    control_type: Option<i32>,
    localized_control_type: &str,
    aria_role: &str,
    aria_properties: &str,
    explicit_multiline: Option<bool>,
) -> EditSignals {
    let search = [aria_role, localized_control_type, aria_properties]
        .into_iter()
        .any(|value| {
            let value = value.to_ascii_lowercase();
            value.contains("searchbox")
                || value.contains("search box")
                || value.contains("search field")
                || value.contains("search-field")
                || value.contains("role=search")
                || value.contains("role:search")
        });
    let multiline = if explicit_multiline == Some(true) {
        Some(true)
    } else {
        let properties = aria_properties.to_ascii_lowercase();
        if properties.contains("multiline=true") || properties.contains("multiline: true") {
            Some(true)
        } else if explicit_multiline == Some(false)
            || properties.contains("multiline=false")
            || properties.contains("multiline: false")
        {
            Some(false)
        } else {
            None
        }
    };
    let is_edit = control_type == Some(UIA_EDIT)
        || localized_control_type.eq_ignore_ascii_case("edit")
        || localized_control_type.eq_ignore_ascii_case("text box")
        || localized_control_type.to_ascii_lowercase().contains("search box")
        || localized_control_type.to_ascii_lowercase().contains("searchbox")
        || localized_control_type.to_ascii_lowercase().contains("search field");
    let browser = framework_id.eq_ignore_ascii_case("Chrome")
        || framework_id.eq_ignore_ascii_case("Gecko");
    EditSignals {
        single_line: if is_edit {
            multiline
                .map(|multiline| !multiline)
                .or_else(|| browser.then_some(true))
        } else {
            None
        },
        search,
    }
}

#[cfg(any(windows, test))]
fn is_password_manager(app: &str) -> bool {
    writepilot_core::apps::classify(app) == writepilot_core::apps::AppClass::PasswordManager
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy)]
struct ConsoleInput<'a> {
    app: &'a str,
    native_class: &'a str,
    automation_id: &'a str,
    password: Option<bool>,
    text_pattern: bool,
    runtime_id: Option<&'a [i32]>,
}

#[cfg(any(windows, test))]
fn classic_console_input(c: ConsoleInput<'_>) -> bool {
    c.password == Some(false) && classic_console_shape(c)
}

#[cfg(any(windows, test))]
fn classic_console_shape(c: ConsoleInput<'_>) -> bool {
    c.native_class == "ConsoleWindowClass"
        && writepilot_core::apps::classify(c.app) == writepilot_core::apps::AppClass::Terminal
        && c.automation_id == "Text Area"
        && c.text_pattern
        && c.runtime_id.is_some_and(|id| !id.is_empty())
}

#[cfg(any(windows, test))]
fn non_editable_target(
    value_read_only: bool,
    document: bool,
    writable_value: bool,
    console: Option<ConsoleInput<'_>>,
) -> bool {
    // The classic console's native Text Area is a Document with TextPattern but no ValuePattern.
    // Its real ReadLine input was verified in Sandbox. This removes only the generic
    // Document assumption; an explicit read-only ValuePattern and all later access gates still win.
    let console_input = console.is_some_and(classic_console_input);
    value_read_only || (document && !writable_value && !console_input)
}

/// UIA text events are subscribed only on an editable text field: a tab, link or
/// page document without the right to type keeps no subscription in another process.
#[cfg(any(windows, test))]
fn text_events_wanted(
    element_known: bool,
    password: bool,
    non_editable: bool,
    text_pattern: bool,
    writable_value: bool,
) -> bool {
    element_known && text_read_wanted(password, non_editable, text_pattern, writable_value)
}

/// The TextPattern reads (range, selection, caret, line, attributes) go only to an editable text
/// field: on a tab, link or page document they kept a CEF main thread busy until Steam
/// stopped responding. Same signs as the UIA subscription, without the RuntimeId need.
#[cfg(any(windows, test))]
fn text_read_wanted(password: bool, non_editable: bool, text_pattern: bool, writable_value: bool) -> bool {
    !password && !non_editable && (text_pattern || writable_value)
}

#[cfg(test)]
mod text_events_tests {
    use super::*;

    #[test]
    fn subscribes_only_on_an_editable_text_field() {
        // Page document without a writable value (a browser tab's page): non_editable is true.
        let document = non_editable_target(false, true, false, None);
        assert!(!text_events_wanted(true, false, document, true, false));
        // Link: explicit read-only ValuePattern.
        assert!(!text_events_wanted(true, false, true, false, false));
        // Tab: neither TextPattern nor ValuePattern.
        assert!(!text_events_wanted(true, false, false, false, false));
        // Password field, even though it is editable.
        assert!(!text_events_wanted(true, true, false, true, true));
        // Element without a RuntimeId cannot be keyed.
        assert!(!text_events_wanted(false, false, false, true, true));
        // Editable fields: TextPattern edit and a writable ValuePattern.
        assert!(text_events_wanted(true, false, false, true, false));
        assert!(text_events_wanted(true, false, false, false, true));
    }

    #[test]
    fn reads_text_only_in_an_editable_text_field() {
        // Page document without a writable value (a browser tab's page, Steam's store page).
        let document = non_editable_target(false, true, false, None);
        assert_eq!(text_read_wanted(false, document, true, false), false);
        // Read-only document that also has a read-only ValuePattern.
        assert_eq!(text_read_wanted(false, non_editable_target(true, true, false, None), true, false), false);
        // Link: explicit read-only ValuePattern, even with a TextPattern.
        assert_eq!(text_read_wanted(false, non_editable_target(true, false, false, None), true, false), false);
        // Tab: neither pattern.
        assert_eq!(text_read_wanted(false, false, false, false), false);
        // Password field.
        assert_eq!(text_read_wanted(true, false, true, true), false);
        // Input box (Edit with a writable ValuePattern and a TextPattern).
        assert_eq!(text_read_wanted(false, non_editable_target(false, false, true, None), true, true), true);
        // contenteditable editor: Document with a writable ValuePattern (Chromium).
        assert_eq!(text_read_wanted(false, non_editable_target(false, true, true, None), true, true), true);
        // TextPattern-only edit control (not a document).
        assert_eq!(text_read_wanted(false, non_editable_target(false, false, false, None), true, false), true);
        // Classic console Text Area: Document with TextPattern, no ValuePattern.
        let console = ConsoleInput { app: "powershell.exe", native_class: "ConsoleWindowClass",
            automation_id: "Text Area", password: Some(false), text_pattern: true, runtime_id: Some(&[42, 123, 4, -1]) };
        let console = non_editable_target(false, true, false, Some(console));
        assert_eq!(text_read_wanted(false, console, true, false), true);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Level {
    Uia,
    Msaa,
    GetGuiThreadInfo,
    #[default]
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// The caret belongs to the element when its left edge is inside the element and it overlaps it vertically:
/// providers can report a text line that extends beyond the editable element. The runtime decides by the same rule
/// whether a suggestion can be drawn at the caret.
pub fn caret_belongs_to_element(element: Rect, caret: Rect) -> bool {
    caret.left >= element.left
        && caret.left <= element.right
        && caret.top <= element.bottom
        && caret.bottom >= element.top
}

#[derive(Clone, PartialEq)]
pub struct Geometry {
    pub caret: Option<Rect>,
    pub line: Option<Rect>,
    pub line_before: Option<(Rect, String)>,
    pub line_step: Option<i32>,
    pub element: Option<Rect>,
    pub dpi: Option<u32>,
    pub font: Option<Font>,
}

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
enum DpiAnchor {
    CaretPoint { x: i32, y: i32 },
    Element(Rect),
}

#[cfg(any(windows, test))]
fn dpi_anchor(caret: Option<Rect>, element: Option<Rect>) -> Option<DpiAnchor> {
    match caret {
        Some(caret) => Some(DpiAnchor::CaretPoint {
            x: caret.left,
            y: caret.top,
        }),
        None => element.map(DpiAnchor::Element),
    }
}

impl std::fmt::Debug for Geometry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Geometry")
            .field("caret", &self.caret)
            .field("line", &self.line)
            .field(
                "line_before",
                &self.line_before.as_ref().map(|(rect, _)| rect),
            )
            .field("line_step", &self.line_step)
            .field("element", &self.element)
            .field("dpi", &self.dpi)
            .field("font", &self.font)
            .finish()
    }
}

#[cfg(any(windows, test))]
fn parse_rectangles(values: &[f64], caret: Option<Rect>) -> Option<Rect> {
    let caret = caret?;
    if values.len() % 4 != 0 {
        return None;
    }
    let mut selected = values.chunks_exact(4).filter_map(|chunk| {
        let [left, top, width, height] = [chunk[0], chunk[1], chunk[2], chunk[3]];
        if [left, top, width, height]
            .iter()
            .any(|v| !v.is_finite() || v.abs() > 100_000.0)
            || width <= 0.0
            || height <= 0.0
        {
            return None;
        }
        let rect = Rect {
            left: left as i32,
            top: top as i32,
            right: (left + width) as i32,
            bottom: (top + height) as i32,
        };
        (rect.top < caret.bottom && caret.top < rect.bottom).then_some(rect)
    });
    let first = selected.next()?;
    Some(selected.fold(first, |acc, r| Rect {
        left: acc.left.min(r.left),
        top: acc.top.min(r.top),
        right: acc.right.max(r.right),
        bottom: acc.bottom.max(r.bottom),
    }))
}

#[cfg(any(windows, test))]
fn visual_prefix_bounds(values: &[f64], text: &str, caret: Rect) -> Option<Rect> {
    if text.is_empty() || text.contains(['\r', '\n', '\u{2028}', '\u{2029}']) { return None; }
    if values.is_empty() || values.len() % 4 != 0 { return None; }
    // Each run is checked against the caret's row: runs in different fonts have different boxes.
    let mut bounds: Option<Rect> = None;
    for chunk in values.chunks_exact(4) {
        let current = union_rectangles(chunk)?;
        if !on_caret_row(current, caret) { return None; }
        bounds = Some(bounds.map_or(current, |previous| Rect {
            left: previous.left.min(current.left), top: previous.top.min(current.top),
            right: previous.right.max(current.right), bottom: previous.bottom.max(current.bottom),
        }));
    }
    bounds
}

#[cfg(test)]
mod visual_prefix_tests {
    use super::*;
    const CARET: Rect = Rect { left: 140, top: 140, right: 141, bottom: 172 };

    #[test]
    fn complete_paragraph_text_cannot_be_paired_with_just_its_last_row() {
        assert_eq!(visual_prefix_bounds(&[100., 106., 200., 32., 100., 140., 40., 32.],
            "A long logical paragraph soft wraps", CARET), None);
        assert_eq!(visual_prefix_bounds(&[100., 106., 200., 66.],
            "A long logical paragraph soft wraps", CARET), None);
        assert_eq!(visual_prefix_bounds(&[100., 140., 40., 32.], "a\nb", CARET), None);
    }

    #[test]
    fn a_smaller_baseline_aligned_fragment_inside_the_caret_row_is_part_of_the_prefix() {
        // Chromium boxes each inline run by its own font: a highlighted command in a smaller
        // font sits inside the line box, so its vertical center is not the caret's.
        assert_eq!(visual_prefix_bounds(&[100., 146., 20., 24., 120., 140., 20., 32.],
            "/cmd word", CARET), Some(Rect { left:100, top:140, right:140, bottom:172 }));
        assert_eq!(visual_prefix_bounds(&[100., 136., 20., 24., 120., 140., 20., 32.],
            "/cmd word", CARET), None, "a box sticking out of the caret row is not proven to be on it");
    }

    #[test]
    fn styled_fragments_on_one_visual_row_still_form_a_prefix() {
        assert_eq!(visual_prefix_bounds(&[100., 140., 20., 32., 120., 140., 20., 32.],
            "word ", CARET), Some(Rect { left:100, top:140, right:140, bottom:172 }));
    }
}

#[cfg(any(windows, test))]
fn union_rectangles(values: &[f64]) -> Option<Rect> {
    if values.len() % 4 != 0 { return None; }
    let mut rectangles = values.chunks_exact(4).filter_map(|chunk| {
        let [left, top, width, height] = [chunk[0], chunk[1], chunk[2], chunk[3]];
        if [left, top, width, height].iter().any(|v| !v.is_finite() || v.abs() > 100_000.0)
            || width <= 0.0 || height <= 0.0 { return None; }
        Some(Rect { left: left as i32, top: top as i32, right: (left + width) as i32, bottom: (top + height) as i32 })
    });
    let first = rectangles.next()?;
    Some(rectangles.fold(first, |acc, r| Rect { left: acc.left.min(r.left), top: acc.top.min(r.top), right: acc.right.max(r.right), bottom: acc.bottom.max(r.bottom) }))
}

#[cfg(any(windows, test))]
fn wrap_line_step(current: Rect, next: Option<Rect>) -> Option<i32> {
    let height = current.bottom.checked_sub(current.top).filter(|h| *h > 0)?;
    let advance = next.and_then(|row| row.top.checked_sub(current.top));
    Some(advance.filter(|step| *step >= height && *step <= height.saturating_mul(5)).unwrap_or(height))
}

#[cfg(test)]
mod rectangle_tests {
    use super::*;
    const TITLE: Rect = Rect {
        left: 516,
        top: 329,
        right: 1380,
        bottom: 387,
    };

    #[test]
    fn accepts_caret_spanning_both_edges_of_title() {
        let caret = Rect { left: 900, top: 325, right: 901, bottom: 390 };
        assert!(caret_belongs_to_element(TITLE, caret));
    }

    #[test]
    fn rejects_caret_wholly_above_or_below_element() {
        let above = Rect { left: 900, top: 260, right: 901, bottom: 320 };
        let below = Rect { left: 900, top: 388, right: 901, bottom: 453 };
        assert!(!caret_belongs_to_element(TITLE, above));
        assert!(!caret_belongs_to_element(TITLE, below));
    }

    #[test]
    fn rejects_caret_outside_element_width() {
        let left = Rect { left: 500, top: 325, right: 501, bottom: 390 };
        let right = Rect { left: 1381, top: 325, right: 1382, bottom: 390 };
        assert!(!caret_belongs_to_element(TITLE, left));
        assert!(!caret_belongs_to_element(TITLE, right));
    }

    #[test]
    fn accepts_caret_extending_below_element() {
        let element = Rect { left: 827, top: 1114, right: 1866, bottom: 1244 };
        let caret = Rect { left: 972, top: 1195, right: 973, bottom: 1351 };
        assert!(caret_belongs_to_element(element, caret));
    }

    #[test]
    fn accepts_zero_height_caret_on_upper_edge() {
        // The edges are inclusive, preserving acceptance of points on the border.
        let caret = Rect { left: 900, top: 329, right: 901, bottom: 329 };
        assert!(caret_belongs_to_element(TITLE, caret));
    }

    #[test]
    fn accepts_caret_touching_element_edges() {
        let upper_left = Rect { left: 516, top: 325, right: 517, bottom: 329 };
        let lower_right = Rect { left: 1380, top: 387, right: 1381, bottom: 390 };
        assert!(caret_belongs_to_element(TITLE, upper_left));
        assert!(caret_belongs_to_element(TITLE, lower_right));
    }

    const CARET: Rect = Rect {
        left: 10,
        top: 20,
        right: 11,
        bottom: 40,
    };
    #[test]
    fn parses_one_rect() {
        assert_eq!(
            parse_rectangles(&[0., 18., 80., 24.], Some(CARET)),
            Some(Rect {
                left: 0,
                top: 18,
                right: 80,
                bottom: 42
            })
        );
    }
    #[test]
    fn selects_caret_line_from_multiple_rectangles() {
        assert_eq!(
            parse_rectangles(&[0., 0., 50., 10., 4., 18., 80., 24.], Some(CARET)),
            Some(Rect {
                left: 4,
                top: 18,
                right: 84,
                bottom: 42
            })
        );
    }
    #[test]
    fn rejects_empty_degenerate_malformed_and_missing_caret() {
        assert_eq!(parse_rectangles(&[], Some(CARET)), None);
        assert_eq!(parse_rectangles(&[0., 0., 0., 10.], Some(CARET)), None);
        assert_eq!(parse_rectangles(&[f64::NAN, 0., 2., 2.], Some(CARET)), None);
        assert_eq!(parse_rectangles(&[0., 18., 80., 24.], None), None);
    }

    #[test]
    fn geometry_debug_does_not_include_line_text() {
        let geometry = Geometry {
            caret: None,
            line: None,
            line_before: Some((CARET, "private line text".into())),
            line_step: None,
            element: None,
            dpi: None,
            font: None,
        };
        assert!(!format!("{geometry:?}").contains("private line text"));
    }

    #[test]
    fn unions_valid_rectangles_without_caret() {
        assert_eq!(union_rectangles(&[0., 100., 20., 16., 4., 154., 30., 16.]), Some(Rect { left: 0, top: 100, right: 34, bottom: 170 }));
        assert_eq!(union_rectangles(&[0., 0., 0., 2.]), None);
    }

    #[test]
    fn wrap_advance_uses_the_following_row_or_the_current_row_height() {
        let current = Rect { left: 1274, top: 741, right: 2226, bottom: 785 };
        let row_at = |top| Rect { top, bottom: top + 44, ..current };
        assert_eq!(wrap_line_step(current, Some(row_at(661))), Some(44)); // previous row 80 px above
        assert_eq!(wrap_line_step(current, None), Some(44)); // last line of a paragraph
        assert_eq!(wrap_line_step(current, Some(row_at(785))), Some(44));
        assert_eq!(wrap_line_step(current, Some(row_at(821))), Some(80)); // genuine forward spacing
        assert_eq!(wrap_line_step(current, Some(row_at(745))), Some(44));
        assert_eq!(wrap_line_step(current, Some(row_at(1000))), Some(44));
        assert_eq!(wrap_line_step(Rect { bottom: 741, ..current }, None), None);
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct Font {
    pub name: Option<String>,
    pub points: Option<f64>,
    pub color: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub foreground: isize,
    pub focus: isize,
    pub pid: u32,
    pub element: u64,
    pub element_id: Vec<i32>,
}

/// Why a field snapshot could not supply text. Codes contain no provider strings or field text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnreadableReason {
    PasswordManager,
    FocusNotVerified,
    UiaUnavailable,
    UiaFocusUnavailable,
    NoTextField,
    TextPatternUnavailable,
    /// The existing Chromium accessibility heuristic matched without a TextPattern.
    ChromiumAccessibilityOff,
    EditorAccessibilitySetup,
    PasswordProtected,
    PasswordStatusUnknown,
    TextDocumentUnavailable,
    TextSelectionUnknown,
    TextCaretUnknown,
    TextContextFailed,
    PlaceholderUnverified,
}

impl UnreadableReason {
    pub const fn code(self) -> &'static str {
        match self {
            Self::PasswordManager => "password_manager",
            Self::FocusNotVerified => "focus_not_verified",
            Self::UiaUnavailable => "uia_unavailable",
            Self::UiaFocusUnavailable => "uia_focus_unavailable",
            Self::NoTextField => "no_text_field",
            Self::TextPatternUnavailable => "text_pattern_unavailable",
            Self::ChromiumAccessibilityOff => "a11y_off",
            Self::EditorAccessibilitySetup => "editor_a11y",
            Self::PasswordProtected => "password_protected",
            Self::PasswordStatusUnknown => "password_status_unknown",
            Self::TextDocumentUnavailable => "text_document_unavailable",
            Self::TextSelectionUnknown => "text_selection_unknown",
            Self::TextCaretUnknown => "text_caret_unknown",
            Self::TextContextFailed => "text_context_failed",
            Self::PlaceholderUnverified => "placeholder_unverified",
        }
    }
}

/// UIA metadata for the element that led to `NoTextField`. Contains no provider strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoTextFieldDetails {
    pub control_type: Option<i32>,
    pub has_text_pattern: bool,
    pub has_value_pattern: bool,
    /// Unknown if either RuntimeId was unavailable or empty.
    pub matches_current_focus: Option<bool>,
}

#[cfg(any(windows, test))]
impl NoTextFieldDetails {
    fn compare_current_focus(
        mut self,
        decision_id: &[i32],
        current_id: Option<&[i32]>,
    ) -> Self {
        self.matches_current_focus = current_id
            .filter(|id| !id.is_empty() && !decision_id.is_empty())
            .map(|id| id == decision_id);
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Timings {
    pub total_ms: u64,
    pub uia_ms: u64,
    pub fallback_ms: u64,
    pub console_helper_launch_us: u64,
    pub console_helper_round_trip_us: u64,
    // Keep reader diagnostics in the defaultable metadata used by synthetic Reading snapshots.
    unreadable_reason: Option<UnreadableReason>,
    no_text_field_details: Option<NoTextFieldDetails>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    pub seq: u64,
    pub at_ms: u64,
    pub field: Field,
    /// `field` when UIA returned a range for the focused element, otherwise `document`.
    pub text_bounds: &'static str,
    pub geometry: Geometry,
    pub target: Target,
    /// RAM-only source lifetime proof. Missing or revoked forbids restoring parked suggestions.
    pub source_lease: Option<SourceLease>,
    /// Both text windows cover their whole field ranges, without truncation or tail retry.
    pub resume_context_complete: bool,
    pub level: Level,
    pub timings: Timings,
    pub accessibility_off: bool,
    pub accessibility_setup_needed: bool,
    /// The focused element is known to have no text field for this foreground window.
    pub no_field: bool,
}

impl Reading {
    /// The reason recorded by `FieldReader` for an unreadable snapshot.
    pub fn unreadable_reason(&self) -> Option<UnreadableReason> {
        self.timings.unreadable_reason
    }

    /// Pattern availability and identity comparison for a `NoTextField` reading.
    pub fn no_text_field_details(&self) -> Option<NoTextFieldDetails> {
        self.timings.no_text_field_details
    }
}

/// Retain Unicode scalar values (the same character boundary contract as core::prompt).
pub fn context_windows(before: &str, after: &str) -> (String, String) {
    (last_chars(before, 16_000), first_chars(after, 1000))
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextEndpoint {
    Start,
    End,
}

/// The same operations used on the provider's existing document and caret ranges. Keeping this
/// boundary independent of COM lets tests inject errors from each actual reading operation.
#[cfg(any(windows, test))]
trait ContextRange: Sized {
    fn clone_range(&self) -> Option<Self>;
    fn set_endpoint(&self, endpoint: TextEndpoint, other: &Self, target: TextEndpoint) -> Option<()>;
    fn text(&self, max_length: i32) -> Option<RangeText>;
    fn move_start(&self, characters: i32) -> Option<i32>;
    fn compare_endpoint(&self, endpoint: TextEndpoint, other: &Self, target: TextEndpoint) -> Option<i32>;
}

#[cfg(any(windows, test))]
trait VisualLineRange: ContextRange {
    fn rectangles(&self) -> Option<Vec<f64>>;
}

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
struct VisualLineBefore {
    bounds: Rect,
    text: String,
    line_step: Option<i32>,
}

#[cfg(any(windows, test))]
fn same_visual_row(a: Rect, b: Rect) -> bool {
    // Qt reports the line box for each character. Match its vertical center, not merely
    // overlapping rectangles: an adjacent row must never become the current row.
    i64::from(a.top) + i64::from(a.bottom) == i64::from(b.top) + i64::from(b.bottom)
}

/// `bounds` is on the caret's visual row: centered on it (Qt line boxes), or lying wholly inside
/// its height (Chromium boxes each inline run by its own font, so a smaller run is not centered).
#[cfg(any(windows, test))]
fn on_caret_row(bounds: Rect, caret: Rect) -> bool {
    same_visual_row(bounds, caret) || (bounds.top >= caret.top && bounds.bottom <= caret.bottom)
}

#[cfg(any(windows, test))]
fn visual_character_bounds(values: &[f64]) -> Option<Option<Rect>> {
    if values.is_empty() { return Some(None); }
    if values.len() % 4 != 0 { return None; }
    let mut bounds = None;
    for chunk in values.chunks_exact(4) {
        let current = union_rectangles(chunk)?;
        bounds = Some(match bounds {
            None => current,
            Some(previous) if same_visual_row(previous, current) => Rect {
                left: previous.left.min(current.left), top: previous.top.min(current.top),
                right: previous.right.max(current.right), bottom: previous.bottom.max(current.bottom),
            },
            Some(_) => return None, // A coarsened unit spanning rows is not a character box.
        });
    }
    Some(bounds)
}

/// Consecutive equal-height character boxes with a horizontal wrap reset prove
/// adjacent LTR rows. Their font boxes
/// can overlap (native Qt5:38px boxes,36px advance), unlike unverified logical
/// TextUnit_Line ranges. An unavailable advance must not discard a proven prefix.
#[cfg(any(windows, test))]
fn character_row_step(current: Rect, previous: Rect) -> Option<i32> {
    let step=current.top.checked_sub(previous.top)?;
    let height=current.bottom.checked_sub(current.top)?;
    let previous_height=previous.bottom.checked_sub(previous.top)?;
    (height>0 && previous_height==height && previous.left>current.left
        && step>0 && step<=height.saturating_mul(5)).then_some(step)
}

/// Qt's TextUnit_Line can mean a logical paragraph, with only its first visual box returned.
/// Walk the provider's character ranges instead; their text and boxes describe the same spans.
#[cfg(any(windows, test))]
fn read_visual_line_before<R: VisualLineRange>(
    document: &R, caret: &R, caret_rect: Rect, within_budget: impl Fn() -> bool,
) -> Option<VisualLineBefore> {
    const MAX_CHARACTER_STEPS: usize = 256;
    if caret_rect.bottom <= caret_rect.top || caret_rect.right < caret_rect.left { return None; }
    let check = || within_budget().then_some(());
    check()?;
    if caret.compare_endpoint(TextEndpoint::Start, caret, TextEndpoint::End)? != 0 { return None; }
    check()?;
    if caret.compare_endpoint(TextEndpoint::Start, document, TextEndpoint::Start)? < 0 { return None; }
    check()?;
    if caret.compare_endpoint(TextEndpoint::End, document, TextEndpoint::End)? > 0 { return None; }
    check()?;
    let cursor = caret.clone_range()?;
    let mut first = None;
    let mut bounds: Option<Rect> = None;
    let mut fragments = Vec::new();
    let mut invisible = Vec::new();
    let mut utf16_length = 0usize;
    let mut complete = false;
    let mut line_step = None;
    for _ in 0..MAX_CHARACTER_STEPS {
        check()?;
        if cursor.compare_endpoint(TextEndpoint::Start, document, TextEndpoint::Start)? == 0 {
            // Leading invisible spaces have no measured visual origin. Do not guess it.
            if !invisible.is_empty() { return None; }
            complete = true;
            break;
        }
        check()?;
        let character = cursor.clone_range()?;
        check()?;
        if character.move_start(-1)? != -1 { return None; }
        check()?;
        if character.compare_endpoint(TextEndpoint::Start, &cursor, TextEndpoint::Start)? >= 0 { return None; }
        check()?;
        if character.compare_endpoint(TextEndpoint::End, &cursor, TextEndpoint::End)? != 0 { return None; }
        check()?;
        if character.compare_endpoint(TextEndpoint::Start, document, TextEndpoint::Start)? < 0 { return None; }
        check()?;
        let text = complete_range_text(&character, MAX_LINE_BEFORE_UTF16)?;
        if text.is_empty() { return None; }
        utf16_length = utf16_length.checked_add(utf16_len(&text))?;
        if utf16_length > MAX_LINE_BEFORE_UTF16 { return None; }
        check()?;
        let character_bounds = visual_character_bounds(&character.rectangles()?)?;
        match character_bounds {
            Some(current) if on_caret_row(current, caret_rect) => {
                if text.contains(['\r', '\n']) { return None; }
                fragments.append(&mut invisible);
                fragments.push(text);
                bounds = Some(match bounds {
                    None => current,
                    Some(previous) => Rect {
                        left: previous.left.min(current.left), top: previous.top.min(current.top),
                        right: previous.right.max(current.right), bottom: previous.bottom.max(current.bottom),
                    },
                });
                check()?;
                first = Some(character.clone_range()?);
            }
            Some(previous) => {
                if i64::from(previous.top) + i64::from(previous.bottom)
                    >= i64::from(caret_rect.top) + i64::from(caret_rect.bottom) { return None; }
                line_step = character_row_step(bounds?, previous);
                complete = true;
                break;
            }
            None => {
                // Spaces with no box can be the soft-wrap separator. Include them only if
                // another character on the current row proves they lie inside this prefix.
                if !text.chars().all(char::is_whitespace) { return None; }
                invisible.push(text);
            }
        }
        check()?;
        cursor.set_endpoint(TextEndpoint::End, &character, TextEndpoint::Start)?;
        check()?;
        if cursor.compare_endpoint(TextEndpoint::Start, &character, TextEndpoint::Start)? != 0 { return None; }
        check()?;
        if cursor.compare_endpoint(TextEndpoint::Start, &cursor, TextEndpoint::End)? != 0 { return None; }
    }
    if !complete { return None; }
    let bounds = bounds?;
    let first = first?;
    check()?;
    let prefix = caret.clone_range()?;
    check()?;
    prefix.set_endpoint(TextEndpoint::Start, &first, TextEndpoint::Start)?;
    check()?;
    if prefix.compare_endpoint(TextEndpoint::Start, &first, TextEndpoint::Start)? != 0 { return None; }
    check()?;
    if prefix.compare_endpoint(TextEndpoint::End, caret, TextEndpoint::End)? != 0 { return None; }
    check()?;
    let text = complete_range_text(&prefix, MAX_LINE_BEFORE_UTF16)?;
    check()?;
    let collected: String = fragments.into_iter().rev().collect();
    if text != collected { return None; }
    let text = remove_object_replacement_characters(&text);
    (!text.is_empty()).then_some(VisualLineBefore { bounds, text, line_step })
}

#[cfg(test)]
mod visual_line_tests {
    use super::*;
    use std::{cell::{Cell, RefCell}, rc::Rc};

    #[derive(Clone)]
    struct Unit { text: String, rectangles: Vec<f64> }
    #[derive(Clone, Copy, Default)]
    enum Fault { #[default] None, MovedCount, NoProgress, ChangedEnd, IgnoredEndpoint, ChangedPrefix }
    struct Provider {
        units: Vec<Unit>, calls: RefCell<Vec<&'static str>>, failure: Option<usize>, fault: Fault,
        minimum_read: usize,
    }
    struct Range { provider: Rc<Provider>, start: Cell<usize>, end: Cell<usize> }
    impl Range {
        fn operation(&self, name: &'static str) -> Option<()> {
            let mut calls = self.provider.calls.borrow_mut();
            calls.push(name);
            (self.provider.failure != Some(calls.len())).then_some(())
        }
        fn point(&self, endpoint: TextEndpoint) -> usize {
            match endpoint { TextEndpoint::Start => self.start.get(), TextEndpoint::End => self.end.get() }
        }
        fn copy(&self) -> Self {
            Self { provider: self.provider.clone(), start: Cell::new(self.start.get()), end: Cell::new(self.end.get()) }
        }
    }
    impl ContextRange for Range {
        fn clone_range(&self) -> Option<Self> { self.operation("clone")?; Some(self.copy()) }
        fn set_endpoint(&self, endpoint: TextEndpoint, other: &Self, target: TextEndpoint) -> Option<()> {
            self.operation("set")?;
            if matches!(self.provider.fault, Fault::IgnoredEndpoint) { return Some(()); }
            match endpoint {
                TextEndpoint::Start => self.start.set(other.point(target)),
                TextEndpoint::End => self.end.set(other.point(target)),
            }
            if self.start.get() > self.end.get() {
                match endpoint {
                    TextEndpoint::Start => self.end.set(self.start.get()),
                    TextEndpoint::End => self.start.set(self.end.get()),
                }
            }
            Some(())
        }
        fn text(&self, max_length: i32) -> Option<RangeText> {
            self.operation("text")?;
            assert!(max_length > 0 && max_length <= BEFORE_CONTEXT_UTF16 as i32 + 1);
            assert!(self.start.get() >= self.provider.minimum_read, "never read outside the chosen field range");
            let mut text: String = self.provider.units[self.start.get()..self.end.get()]
                .iter().map(|unit| unit.text.as_str()).collect();
            if matches!(self.provider.fault, Fault::ChangedPrefix) && self.end.get() - self.start.get() > 1 {
                text.push('X');
            }
            let raw: Vec<_> = text.encode_utf16().take(max_length as usize).collect();
            decode_range_text(&raw, max_length as usize)
        }
        fn move_start(&self, count: i32) -> Option<i32> {
            self.operation("move-character")?;
            assert_eq!(count, -1);
            if !matches!(self.provider.fault, Fault::NoProgress) { self.start.set(self.start.get().saturating_sub(1)); }
            if matches!(self.provider.fault, Fault::ChangedEnd) { self.end.set(self.end.get().saturating_sub(1)); }
            Some(if matches!(self.provider.fault, Fault::MovedCount) { -2 } else { -1 })
        }
        fn compare_endpoint(&self, endpoint: TextEndpoint, other: &Self, target: TextEndpoint) -> Option<i32> {
            self.operation("compare")?;
            // Only the sign is a UIA contract. Deliberately do not expose a character index.
            Some(match self.point(endpoint).cmp(&other.point(target)) {
                std::cmp::Ordering::Less => -91, std::cmp::Ordering::Equal => 0, std::cmp::Ordering::Greater => 73,
            })
        }
    }
    impl VisualLineRange for Range {
        fn rectangles(&self) -> Option<Vec<f64>> {
            self.operation("rectangles")?;
            assert_eq!(self.end.get() - self.start.get(), 1, "only individual provider character units have trustworthy boxes");
            Some(self.provider.units[self.start.get()].rectangles.clone())
        }
    }
    fn unit(text: &str, x: i32, y: i32, width: i32) -> Unit {
        Unit { text: text.into(), rectangles: vec![x as f64, y as f64, width as f64, 32.] }
    }
    fn invisible(text: &str) -> Unit { Unit { text: text.into(), rectangles: Vec::new() } }
    fn ranges(units: Vec<Unit>, failure: Option<usize>, fault: Fault, minimum_read: usize) -> (Range, Range) {
        let end = units.len();
        let provider = Rc::new(Provider { units, calls: RefCell::default(), failure, fault, minimum_read });
        let document = Range { provider, start: Cell::new(minimum_read), end: Cell::new(end) };
        let caret = document.copy(); caret.start.set(end);
        (document, caret)
    }
    const CARET: Rect = Rect { left: 1724, right: 1724, top: 1422, bottom: 1454 };
    fn observed(failure: Option<usize>, fault: Fault) -> (Range, Range) {
        let mut units = vec![unit("к", 2158, 1388, 14), invisible(" ")];
        for (text, x, width) in [("п",1608,16),("р",1622,16),("а",1638,14),("в",1654,14),
            ("о",1668,16),("м",1684,20),("у",1702,14),(" ",1718,6)] {
            units.push(unit(text, x, 1422, width));
        }
        ranges(units, failure, fault, 0)
    }
    #[test]
    fn observed_qt_soft_wrap_uses_only_current_character_ranges_and_measures_34px() {
        let (document, caret) = observed(None, Fault::None);
        assert_eq!(read_visual_line_before(&document, &caret, CARET, || true), Some(VisualLineBefore {
            bounds: Rect { left: 1608, top: 1422, right: 1724, bottom: 1454 },
            text: "правому ".into(), line_step: Some(34),
        }));
    }
    #[test]
    fn overlapping_qt_character_boxes_preserve_prefix_and_measured_36px_advance() {
        // Native Qt5: line boxes are38px tall while visual rows advance36px.
        let make = |text: &str, x, y, width| Unit {
            text: text.into(), rectangles:vec![x as f64,y as f64,width as f64,38.],
        };
        let (document,caret)=ranges(vec![make("x",2406,1376,8),invisible(" "),
            make("a",1522,1412,10),make("b",1532,1412,14)],None,Fault::None,0);
        assert_eq!(read_visual_line_before(&document,&caret,
            Rect{left:1546,right:1546,top:1412,bottom:1450},||true),Some(VisualLineBefore {
            bounds:Rect{left:1522,right:1546,top:1412,bottom:1450},text:"ab".into(),line_step:Some(36),
        }));
    }
    #[test]
    fn same_line_style_offsets_do_not_become_a_wrapped_hint_row_advance() {
        for (height,x) in [(20.,1500.),(38.,1500.)] {
            let previous=Unit{text:"x".into(),rectangles:vec![x,1405.,10.,height]};
            let current=Unit{text:"a".into(),rectangles:vec![1522.,1412.,10.,38.]};
            let (document,caret)=ranges(vec![previous,current],None,Fault::None,0);
            let recovered=read_visual_line_before(&document,&caret,
                Rect{left:1532,right:1532,top:1412,bottom:1450},||true).unwrap();
            assert_eq!(recovered.text,"a");
            assert_eq!(recovered.line_step,None,"same-line style movement is not a row");
        }
    }
    #[test]
    fn a_smaller_styled_run_inside_the_caret_row_continues_the_prefix() {
        // A highlighted command at the row start drawn in a smaller font: its box lies inside
        // the caret's row but its center is lower than the caret's.
        let small = |text: &str, x: i32| Unit { text: text.into(), rectangles: vec![x as f64, 1428., 10., 24.] };
        let (document, caret) = ranges(vec![small("/", 1600), small("r", 1610), unit(" ", 1620, 1422, 6),
            unit("a", 1626, 1422, 14)], None, Fault::None, 0);
        assert_eq!(read_visual_line_before(&document, &caret, Rect { left:1640, right:1640, ..CARET }, || true), Some(VisualLineBefore {
            bounds: Rect { left:1600, right:1640, top:1422, bottom:1454 }, text:"/r a".into(), line_step:None,
        }));
    }

    #[test]
    fn unicode_provider_units_and_invisible_inner_spaces_keep_their_exact_range_text() {
        let (document, caret) = ranges(vec![unit("x", 2000, 1388, 10), invisible(" "),
            unit("🦙",1608,1422,20), invisible(" "), unit("e\u{301}",1634,1422,16)], None, Fault::None, 0);
        assert_eq!(read_visual_line_before(&document, &caret, Rect { left:1650, right:1650, ..CARET }, || true), Some(VisualLineBefore {
            bounds: Rect { left:1608, right:1650, top:1422, bottom:1454 }, text:"🦙 e\u{301}".into(), line_step:Some(34),
        }));
    }
    #[test]
    fn document_start_stops_before_outside_text_and_does_not_invent_a_neighbor_step() {
        let (document, caret) = ranges(vec![unit("OUTSIDE",0,1388,20), unit("🦙",1608,1422,20), unit("a",1628,1422,12)],
            None, Fault::None, 1);
        assert_eq!(read_visual_line_before(&document, &caret, Rect { left:1640, right:1640, ..CARET }, || true), Some(VisualLineBefore {
            bounds:Rect { left:1608, right:1640, top:1422, bottom:1454 }, text:"🦙a".into(), line_step:None,
        }));
    }
    #[test]
    fn missing_progress_changed_endpoints_and_changed_prefix_fail_closed() {
        for fault in [Fault::MovedCount, Fault::NoProgress, Fault::ChangedEnd, Fault::IgnoredEndpoint, Fault::ChangedPrefix] {
            let (document, caret) = observed(None, fault);
            assert_eq!(read_visual_line_before(&document, &caret, CARET, || true), None);
        }
    }
    #[test]
    fn every_failed_provider_operation_is_unknown_instead_of_a_partial_visual_prefix() {
        let (document, caret) = observed(None, Fault::None);
        assert!(read_visual_line_before(&document, &caret, CARET, || true).is_some());
        let operations = document.provider.calls.borrow().len();
        for failure in 1..=operations {
            let (document, caret) = observed(Some(failure), Fault::None);
            assert_eq!(read_visual_line_before(&document, &caret, CARET, || true), None, "operation {failure}");
        }
    }
    #[test]
    fn budget_or_step_limit_never_publishes_an_unproven_partial_row() {
        let (document, caret) = observed(None, Fault::None);
        let remaining = Cell::new(30);
        assert_eq!(read_visual_line_before(&document, &caret, CARET, || { remaining.set(remaining.get() - 1); remaining.get() > 0 }), None);
        let units = (0..300).map(|i| unit("x",i,1422,1)).collect();
        let (document, caret) = ranges(units, None, Fault::None, 0);
        assert_eq!(read_visual_line_before(&document, &caret, CARET, || true), None);
        assert!(document.provider.calls.borrow().len() < 5_000);
    }
    #[test]
    fn unmeasured_nonspace_malformed_or_multiple_visual_rows_cannot_be_a_character_box() {
        for bad in [invisible("X"), Unit { text:"X".into(), rectangles:vec![0.,1422.,f64::NAN,32.] },
            Unit { text:"XY".into(), rectangles:vec![0.,1388.,20.,32.,0.,1422.,20.,32.] }] {
            let (document, caret) = ranges(vec![bad], None, Fault::None, 0);
            assert_eq!(read_visual_line_before(&document, &caret, CARET, || true), None);
        }
    }

    #[test]
    fn a_full_selection_with_an_empty_end_alias_reads_only_its_editor_context() {
        let fixture = "He go to the office yesterday.";
        let (document, caret) = ranges(vec![unit(fixture,100,1422,80), invisible("")],None,Fault::None,0);
        document.end.set(1);
        let selection = caret.copy();
        selection.start.set(0);
        assert_eq!(
            read_context_at_editor_anchor(&document, &caret, Some(&selection), |_| true, |_, _| true),
            Some((fixture.into(), String::new(), true)),
        );
    }

    #[test]
    fn a_selection_end_alias_requires_the_original_range_and_exact_collapse() {
        let (document, caret) = ranges(vec![unit("input",100,1422,80), invisible(""), invisible("")],None,Fault::None,0);
        document.end.set(1);
        let selection = caret.copy();
        selection.start.set(0);
        assert!(read_context_at_editor_anchor(&document, &caret, Some(&selection), |range| range.start.get() != 0, |_, _| true).is_none());
        selection.end.set(2);
        assert!(read_context_at_editor_anchor(&document, &caret, Some(&selection), |_| true, |_, _| true).is_none());
        assert!(!document.provider.calls.borrow().contains(&"text"));
    }

    #[test]
    fn an_owned_selection_end_alias_never_skips_a_real_character() {
        let (document, caret) = ranges(vec![unit("input",100,1422,80), invisible(" ")],None,Fault::None,0);
        document.end.set(1);
        let selection = caret.copy();
        selection.start.set(0);
        assert!(read_context_at_editor_anchor(&document, &caret, Some(&selection), |_| true, |_, _| true).is_none());
    }

    #[test]
    fn a_selection_end_alias_rejects_partial_or_changed_full_selection() {
        let (document, caret) = ranges(vec![unit("first ",0,0,20), unit("second",20,0,20), invisible("")],None,Fault::None,0);
        document.end.set(2);
        let selection = caret.copy();
        selection.start.set(1);
        assert!(read_context_at_editor_anchor(&document, &caret, Some(&selection), |_| true, |_, _| true).is_none());
        selection.start.set(0);
        let revalidated = Cell::new(false);
        assert!(read_context_at_editor_anchor(&document, &caret, Some(&selection), |_| true, |_, whole| {
            assert_eq!(whole, "first second");
            revalidated.set(true);
            false
        }).is_none());
        assert!(revalidated.get());
    }

    #[test]
    fn a_scoped_empty_anchor_after_the_document_maps_to_its_end() {
        let (document,caret)=ranges(vec![unit("real input",100,1422,80),invisible("")],None,Fault::None,0);
        document.end.set(1);
        let alias=context_boundary_alias(&document,&caret).expect("empty boundary alias");
        assert_eq!((alias.start.get(),alias.end.get()),(1,1));
        let prefix=document.copy();prefix.set_endpoint(TextEndpoint::End,&alias,TextEndpoint::Start).unwrap();
        assert_eq!(prefix.text(2049).unwrap().text,"real input");
    }

    #[test]
    fn a_scoped_empty_anchor_before_the_document_maps_to_its_start() {
        let (document,caret)=ranges(vec![invisible(""),unit("real input",100,1422,80)],None,Fault::None,0);
        document.start.set(1);caret.start.set(0);caret.end.set(0);
        let alias=context_boundary_alias(&document,&caret).expect("empty boundary alias");
        assert_eq!((alias.start.get(),alias.end.get()),(1,1));
    }

    #[test]
    fn boundary_alias_never_discards_real_text_whitespace_or_a_partial_surrogate() {
        for gap in ["UI label"," ","\n","\u{fffc}","😀"] {
            let (document,caret)=ranges(vec![unit("real input",100,1422,80),invisible(gap)],None,Fault::None,0);
            document.end.set(1);
            assert!(context_boundary_alias(&document,&caret).is_none(),"gap {gap:?}");
        }
    }

    #[test]
    fn failed_boundary_alias_queries_or_ignored_endpoints_never_authorize_a_read() {
        let make=|failure,fault| {
            let (document,caret)=ranges(vec![unit("real input",100,1422,80),invisible("")],failure,fault,0);
            document.end.set(1);(document,caret)
        };
        let (document,caret)=make(None,Fault::None);
        assert!(context_boundary_alias(&document,&caret).is_some());
        let calls=document.provider.calls.borrow().len();
        for failed in 1..=calls {
            let (document,caret)=make(Some(failed),Fault::None);
            assert!(context_boundary_alias(&document,&caret).is_none(),"operation {failed}");
        }
        let (document,caret)=make(None,Fault::IgnoredEndpoint);
        assert!(context_boundary_alias(&document,&caret).is_none());
    }
}

#[cfg(any(windows, test))]
struct RangeText {
    text: String,
    utf16_length: usize,
}

#[cfg(any(windows, test))]
fn decode_range_text(raw: &[u16], limit: usize) -> Option<RangeText> {
    // GetText's cap can split the final surrogate pair. Preserve the original length as the
    // truncation signal, but never manufacture U+FFFD and count it as a real context character.
    let complete = if raw.len() == limit && raw.last().is_some_and(|unit| (0xD800..=0xDBFF).contains(unit)) {
        &raw[..raw.len() - 1]
    } else {
        raw
    };
    Some(RangeText { text: String::from_utf16(complete).ok()?, utf16_length: raw.len() })
}

#[cfg(any(windows, test))]
struct ContextCaret<R> {
    range: R,
    position_known: bool,
}

#[cfg(any(windows, test))]
fn choose_context_caret<R: ContextRange>(active: Option<R>, selected: Option<R>, selection_empty: Option<bool>, document: &R) -> Option<ContextCaret<R>> {
    let active = active.filter(|range| {
        range.compare_endpoint(TextEndpoint::Start,range,TextEndpoint::End) == Some(0)
            && document.compare_endpoint(TextEndpoint::Start,range,TextEndpoint::Start).is_some_and(|v|v <= 0)
            && document.compare_endpoint(TextEndpoint::End,range,TextEndpoint::End).is_some_and(|v|v >= 0)
    });
    let position_known = active.is_some() || (selected.is_some() && selection_empty.is_some());
    Some(ContextCaret { range: active.or(selected).or_else(|| document.clone_range())?, position_known })
}

/// Canonicalize an empty provider anchor immediately outside a document edge.
/// The caller MUST independently prove that the caret is enclosed by the focused
/// editor. Distinct UIA positions can have no text between them (observed CEF
/// paragraph-end caret). No real character, whitespace or partial UTF-16 unit
/// may be discarded; endpoint failures and ignored mutations remain unknown.
#[cfg(any(windows, test))]
fn context_boundary_alias<R: ContextRange>(document: &R, caret: &R) -> Option<R> {
    if caret.compare_endpoint(TextEndpoint::Start,caret,TextEndpoint::End)? != 0 { return None; }
    let left = document.compare_endpoint(TextEndpoint::Start,caret,TextEndpoint::Start)? > 0;
    let right = document.compare_endpoint(TextEndpoint::End,caret,TextEndpoint::End)? < 0;
    if left == right { return None; }
    let (edge_endpoint,opposite) = if right { (TextEndpoint::End,TextEndpoint::Start) } else { (TextEndpoint::Start,TextEndpoint::End) };
    let edge = document.clone_range()?;
    edge.set_endpoint(opposite,document,edge_endpoint)?;
    if edge.compare_endpoint(TextEndpoint::Start,document,edge_endpoint)? != 0
        || edge.compare_endpoint(TextEndpoint::End,document,edge_endpoint)? != 0 { return None; }
    let (start,end) = if right { (&edge,caret) } else { (caret,&edge) };
    let gap = start.clone_range()?;
    gap.set_endpoint(TextEndpoint::End,end,TextEndpoint::Start)?;
    if gap.compare_endpoint(TextEndpoint::Start,start,TextEndpoint::Start)? != 0
        || gap.compare_endpoint(TextEndpoint::End,end,TextEndpoint::Start)? != 0 { return None; }
    let text = gap.text(1)?;
    (text.utf16_length == 0 && text.text.is_empty()).then_some(edge)
}

#[cfg(any(windows, test))]
fn choose_context_document<R>(
    own: Option<R>,
    classic_console: bool,
    document: impl FnOnce() -> Option<R>,
) -> Option<(R, &'static str)> {
    // Console Text Area is the screen itself. Its RangeFromChild may succeed with an
    // empty range; splitting that range at the real caret silently discards the footer.
    // Ordinary controls keep their field boundary, even when that field is empty.
    match own.filter(|_| !classic_console) {
        Some(range) => Some((range, "field")),
        None => document().map(|range| (range, "document")),
    }
}

#[cfg(any(windows, test))]
fn read_context_proven<R: ContextRange>(document: &R, caret: &R) -> Option<(String, String, bool)> {
    // Moving an endpoint to a range outside the chosen field can expand the
    // range into sibling UI. Validate ownership before any text read.
    if document.compare_endpoint(TextEndpoint::Start, caret, TextEndpoint::Start)? > 0
        || document.compare_endpoint(TextEndpoint::End, caret, TextEndpoint::End)? < 0
    { return None; }
    let before = document.clone_range().and_then(|range| {
        range.set_endpoint(TextEndpoint::End, caret, TextEndpoint::End)?;
        Some(range)
    });
    let after = document.clone_range().and_then(|range| {
        range.set_endpoint(TextEndpoint::Start, caret, TextEndpoint::End)?;
        Some(range)
    });
    let (before, full_before) = read_before(&before?)?;
    let (after, full_after) = read_after(&after?)?;
    Some((before, after, full_before && full_after))
}

#[cfg(any(windows, test))]
fn read_context_at_editor_anchor<R: ContextRange>(
    document: &R,
    caret: &R,
    original_selection: Option<&R>,
    owns_range: impl Fn(&R) -> bool,
    revalidate_full_selection: impl FnOnce(&R, &str) -> bool,
) -> Option<(String, String, bool)> {
    read_context_proven(document, caret).or_else(|| {
        if !owns_range(caret) {
            return None;
        }
        let Some(selection) = original_selection else {
            let canonical = context_boundary_alias(document, caret)?;
            return read_context_proven(document, &canonical);
        };

        // A full selection can have a provider-specific, textually empty end
        // position just beyond the editor document. Do not treat a partial
        // selection, another editor's endpoint, or unknown ownership as an alias.
        if document.compare_endpoint(TextEndpoint::Start, selection, TextEndpoint::Start) != Some(0)
            || !document.compare_endpoint(TextEndpoint::End, selection, TextEndpoint::End).is_some_and(|v| v < 0)
            || caret.compare_endpoint(TextEndpoint::Start, selection, TextEndpoint::End) != Some(0)
            || caret.compare_endpoint(TextEndpoint::End, selection, TextEndpoint::End) != Some(0)
            || !owns_range(selection)
        {
            return None;
        }
        let canonical = context_boundary_alias(document, caret)?;
        let whole = complete_range_text(document, BEFORE_CONTEXT_UTF16)?;
        let selected = complete_range_text(selection, BEFORE_CONTEXT_UTF16)?;
        if whole.is_empty() || selected != whole {
            return None;
        }
        let context = read_context_proven(document, &canonical)?;
        if !context.2 || !context.1.is_empty()
            || context.0 != remove_object_replacement_characters(&whole)
            || !revalidate_full_selection(selection, &whole)
        {
            return None;
        }
        Some(context)
    })
}

#[cfg(test)]
fn read_context<R: ContextRange>(document: &R, caret: &R) -> Option<(String, String)> {
    read_context_proven(document, caret).map(|(before, after, _)| (before, after))
}

#[cfg(any(windows, test))]
const BEFORE_CONTEXT_UTF16: usize = 32_000;
#[cfg(any(windows, test))]
const AFTER_CONTEXT_UTF16: usize = 2_000;

/// Only a complete range may be called empty or used as an entire selection/line. The extra unit
/// distinguishes a complete result at the limit from a clipped prefix; no full-length probe is needed.
#[cfg(any(windows, test))]
fn complete_range_text<R: ContextRange>(range: &R, max_utf16: usize) -> Option<String> {
    let text = range.text(i32::try_from(max_utf16.checked_add(1)?).ok()?)?;
    (text.utf16_length <= max_utf16).then_some(text.text)
}

#[cfg(any(windows, test))]
fn range_is_empty<R: ContextRange>(range: &R) -> Option<bool> {
    Some(range.text(1)?.utf16_length == 0)
}

#[cfg(any(windows, test))]
fn read_before<R: ContextRange>(range: &R) -> Option<(String, bool)> {
    let prefix = range.text((BEFORE_CONTEXT_UTF16 + 1) as i32)?;
    let length = prefix.utf16_length;
    if length <= BEFORE_CONTEXT_UTF16 {
        let text = remove_object_replacement_characters(&prefix.text);
        let complete = text.chars().count() <= 16_000;
        return Some((last_chars(&text, 16_000), complete));
    }
    if length > BEFORE_CONTEXT_UTF16 + 1 { return None; }
    // Preserve the old short-field path. Only an overflowing range needs navigation from its
    // already established end. Character units can be words/paragraphs in some providers.
    let deadline = Instant::now() + Duration::from_millis(250);
    let within_budget = || (Instant::now() < deadline).then_some(());
    for count in [16_000, 4_000, 1_000, 250, 1] {
        within_budget()?;
        let tail = range.clone_range()?;
        within_budget()?;
        tail.set_endpoint(TextEndpoint::Start, range, TextEndpoint::End)?;
        within_budget()?;
        let moved = tail.move_start(-count)?;
        if moved >= 0 || moved < -count { return None; }
        within_budget()?;
        if tail.compare_endpoint(TextEndpoint::Start, range, TextEndpoint::Start)? < 0 {
            within_budget()?;
            tail.set_endpoint(TextEndpoint::Start, range, TextEndpoint::Start)?;
        }
        within_budget()?;
        if tail.compare_endpoint(TextEndpoint::End, range, TextEndpoint::End)? != 0 { return None; }
        within_budget()?;
        let text = tail.text((BEFORE_CONTEXT_UTF16 + 1) as i32)?;
        let length = text.utf16_length;
        if length <= BEFORE_CONTEXT_UTF16 {
            let text = remove_object_replacement_characters(&text.text);
            // An empty result after an overflowing prefix is not proof of an empty document.
            return (!text.is_empty()).then(|| (last_chars(&text, 16_000), false));
        }
        if length > BEFORE_CONTEXT_UTF16 + 1 { return None; }
    }
    None
}

#[cfg(any(windows, test))]
fn read_after<R: ContextRange>(range: &R) -> Option<(String, bool)> {
    let raw = range.text((AFTER_CONTEXT_UTF16 + 1) as i32)?;
    let length = raw.utf16_length;
    if length > AFTER_CONTEXT_UTF16 + 1 { return None; }
    let text = remove_object_replacement_characters(&raw.text);
    // A capped prefix made entirely of embedded objects must not stand for empty text after the
    // caret: real text may follow the cap. Either the range is complete or 1000 real scalars exist.
    (length <= AFTER_CONTEXT_UTF16 || text.chars().count() >= 1000)
        .then(|| (first_chars(&text, 1000), length <= AFTER_CONTEXT_UTF16 && text.chars().count() <= 1000))
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TextReadState {
    Unavailable(UnreadableReason),
    Failed(UnreadableReason),
    Complete,
}

#[cfg(test)]
impl Default for TextReadState {
    fn default() -> Self {
        Self::Unavailable(UnreadableReason::TextPatternUnavailable)
    }
}

#[cfg(any(windows, test))]
impl TextReadState {
    fn allows_compatibility_text(self) -> bool {
        matches!(self, Self::Unavailable(_))
    }

    fn unreadable_reason(self, readable: bool, no_field: bool) -> Option<UnreadableReason> {
        if readable {
            return None;
        }
        match self {
            Self::Unavailable(UnreadableReason::TextPatternUnavailable) if no_field => {
                Some(UnreadableReason::NoTextField)
            }
            Self::Unavailable(reason) | Self::Failed(reason) => Some(reason),
            Self::Complete => None,
        }
    }
}

#[cfg(any(windows, test))]
fn context_anchor_failure(selection_known: bool, position_known: bool) -> Option<UnreadableReason> {
    if !selection_known {
        Some(UnreadableReason::TextSelectionUnknown)
    } else if !position_known {
        Some(UnreadableReason::TextCaretUnknown)
    } else {
        None
    }
}

#[cfg(any(windows, test))]
#[cfg_attr(test, derive(Default))]
struct FieldEvidence {
    text_read: TextReadState,
    writable_value: bool,
    has_caret: bool,
    level: Level,
    accessibility_blocked: bool,
    password: bool,
}

/// `None` means the focus was rejected by the foreground-window check.
#[cfg(any(windows, test))]
fn no_text_field(focused: Option<FieldEvidence>) -> bool {
    focused.is_none_or(|field| {
        matches!(field.text_read, TextReadState::Unavailable(_))
            && !field.writable_value
            && !field.has_caret
            && field.level == Level::None
            && !field.accessibility_blocked
            && !field.password
    })
}

#[cfg(any(windows, test))]
fn focused_text_candidate(
    control_type: Option<i32>,
    has_text: impl FnOnce() -> bool,
    has_value: impl FnOnce() -> bool,
) -> bool {
    matches!(control_type, Some(UIA_EDIT | UIA_DOCUMENT)) && (has_text() || has_value())
}

#[cfg(test)]
mod context_read_tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    struct FakeRange {
        calls: Rc<RefCell<Vec<&'static str>>>,
        fail: Option<usize>,
        side: Cell<TextEndpoint>,
        before: String,
        after: String,
    }
    impl FakeRange {
        fn operation(&self, name: &'static str) -> Option<()> {
            let mut calls = self.calls.borrow_mut();
            calls.push(name);
            (self.fail != Some(calls.len())).then_some(())
        }
    }
    impl ContextRange for FakeRange {
        fn clone_range(&self) -> Option<Self> {
            self.operation("clone")?;
            Some(Self { calls: self.calls.clone(), fail: self.fail, side: Cell::new(self.side.get()), before: self.before.clone(), after: self.after.clone() })
        }
        fn set_endpoint(&self, endpoint: TextEndpoint, _other: &Self, target: TextEndpoint) -> Option<()> {
            assert_eq!(target, TextEndpoint::End);
            self.operation("move")?;
            self.side.set(endpoint);
            Some(())
        }
        fn text(&self, _max_length: i32) -> Option<RangeText> {
            self.operation("text")?;
            let text = if self.side.get() == TextEndpoint::End { self.before.clone() } else { self.after.clone() };
            Some(RangeText { utf16_length: utf16_len(&text), text })
        }
        fn move_start(&self, _characters: i32) -> Option<i32> { panic!("short ranges must not move by characters") }
        fn compare_endpoint(&self, _endpoint: TextEndpoint, _other: &Self, _target: TextEndpoint) -> Option<i32> {
            self.operation("compare")?;
            Some(0)
        }
    }
    fn range(before: &str, after: &str, fail: Option<usize>) -> FakeRange {
        FakeRange { calls: Rc::default(), fail, side: Cell::new(TextEndpoint::Start), before: before.into(), after: after.into() }
    }

    #[test]
    fn a_failed_clone_move_or_read_is_unknown_not_successful_empty_text() {
        for failure in 1..=8 {
            let document = range("Before 🦙", "After", Some(failure));
            assert_eq!(read_context(&document, &document), None, "operation {failure}");
        }
    }

    #[test]
    fn a_successful_empty_read_remains_readable_and_preserves_range_operation_order() {
        let document = range("", "", None);
        assert_eq!(read_context(&document, &document), Some((String::new(), String::new())));
        assert_eq!(*document.calls.borrow(), ["compare", "compare", "clone", "move", "clone", "move", "text", "text"]);
        let document = range("Before 🦙\u{fffc}", "After", None);
        assert_eq!(read_context(&document, &document), Some(("Before 🦙".into(), "After".into())));
    }

    #[test]
    fn only_unavailable_text_pattern_can_use_compatibility_text() {
        assert!(TextReadState::Unavailable(UnreadableReason::TextPatternUnavailable).allows_compatibility_text());
        assert!(!TextReadState::Failed(UnreadableReason::TextContextFailed).allows_compatibility_text());
        assert!(!TextReadState::Complete.allows_compatibility_text());
    }

    #[test]
    fn a_window_without_text_field_evidence_reports_no_field() {
        assert!(no_text_field(Some(FieldEvidence::default())));
    }

    #[test]
    fn no_text_field_details_compare_full_nonempty_runtime_ids() {
        let details = NoTextFieldDetails {
            control_type: Some(50033),
            has_text_pattern: false,
            has_value_pattern: true,
            matches_current_focus: None,
        };
        let decision = [42, 7, 9];
        for (fresh, expected) in [
            (Some(decision.as_slice()), Some(true)),
            (Some(&[42, 7][..]), Some(false)),
            (Some(&[42, 7, 8][..]), Some(false)),
            (Some(&[][..]), None),
            (None, None),
        ] {
            assert_eq!(
                details.compare_current_focus(&decision, fresh),
                NoTextFieldDetails { matches_current_focus: expected, ..details },
            );
        }
        assert_eq!(
            details.compare_current_focus(&[], Some(&decision)).matches_current_focus,
            None,
        );
    }

    #[test]
    fn a_fresh_edit_or_document_is_a_candidate_with_either_pattern() {
        for control_type in [Some(50004), Some(50030)] {
            assert!(focused_text_candidate(control_type, || true, || unreachable!()));
            assert!(focused_text_candidate(control_type, || false, || true));
            assert!(!focused_text_candidate(control_type, || false, || false));
        }
        for control_type in [Some(50033), None] {
            assert!(!focused_text_candidate(control_type, || unreachable!(), || unreachable!()));
        }
    }

    #[test]
    fn a_failed_text_pattern_read_still_reports_a_field() {
        assert!(!no_text_field(Some(FieldEvidence {
            text_read: TextReadState::Failed(UnreadableReason::TextContextFailed),
            ..FieldEvidence::default()
        })));
    }

    #[test]
    fn unreadable_field_reports_the_reason_for_its_read_stage() {
        use TextReadState::{Failed, Unavailable};
        use UnreadableReason::*;

        for (state, no_field, code) in [
            (Unavailable(UiaUnavailable), true, "uia_unavailable"),
            (Unavailable(UiaFocusUnavailable), true, "uia_focus_unavailable"),
            (Unavailable(TextPatternUnavailable), true, "no_text_field"),
            (Unavailable(TextPatternUnavailable), false, "text_pattern_unavailable"),
            (Unavailable(ChromiumAccessibilityOff), false, "a11y_off"),
            (Failed(EditorAccessibilitySetup), false, "editor_a11y"),
            (Failed(PasswordProtected), false, "password_protected"),
            (Failed(PasswordStatusUnknown), false, "password_status_unknown"),
            (Failed(TextDocumentUnavailable), false, "text_document_unavailable"),
            (Failed(TextSelectionUnknown), false, "text_selection_unknown"),
            (Failed(TextCaretUnknown), false, "text_caret_unknown"),
            (Failed(TextContextFailed), false, "text_context_failed"),
            (Failed(PlaceholderUnverified), false, "placeholder_unverified"),
        ] {
            assert_eq!(state.unreadable_reason(false, no_field).map(UnreadableReason::code), Some(code));
        }
    }

    #[test]
    fn readable_fields_have_no_reason_after_uia_or_compatibility_success() {
        assert_eq!(TextReadState::Complete.unreadable_reason(true, false), None);
        assert_eq!(
            TextReadState::Unavailable(UnreadableReason::ChromiumAccessibilityOff)
                .unreadable_reason(true, false),
            None,
        );
        assert_eq!(
            TextReadState::Unavailable(UnreadableReason::TextPatternUnavailable)
                .unreadable_reason(true, true),
            None,
        );
    }

    #[test]
    fn focus_only_snapshots_have_distinct_reason_codes() {
        assert_eq!(UnreadableReason::PasswordManager.code(), "password_manager");
        assert_eq!(UnreadableReason::FocusNotVerified.code(), "focus_not_verified");
    }

    #[test]
    fn context_requires_known_selection_and_caret_position() {
        use UnreadableReason::{TextCaretUnknown, TextSelectionUnknown};

        assert_eq!(context_anchor_failure(false, true), Some(TextSelectionUnknown));
        assert_eq!(context_anchor_failure(false, false), Some(TextSelectionUnknown));
        assert_eq!(context_anchor_failure(true, false), Some(TextCaretUnknown));
        assert_eq!(context_anchor_failure(true, true), None);
    }

    #[test]
    fn each_text_field_signal_is_enough_to_prevent_no_field() {
        for evidence in [
            FieldEvidence { text_read: TextReadState::Complete, ..FieldEvidence::default() },
            FieldEvidence { has_caret: true, ..FieldEvidence::default() },
            FieldEvidence { writable_value: true, ..FieldEvidence::default() },
            FieldEvidence { level: Level::Msaa, ..FieldEvidence::default() },
            FieldEvidence { accessibility_blocked: true, ..FieldEvidence::default() },
            FieldEvidence { password: true, ..FieldEvidence::default() },
        ] {
            assert!(!no_text_field(Some(evidence)));
        }
    }

    #[test]
    fn focus_outside_the_foreground_reports_no_field() {
        assert!(no_text_field(None));
    }

    #[test]
    fn missing_active_caret_and_selection_do_not_turn_the_document_end_into_a_caret() {
        let document = range("field text", "", None);
        let fallback = choose_context_caret(None, None, None, &document).unwrap();
        assert!(!fallback.position_known, "document clone remains geometry-only");
        assert!(fallback.range.text(100).is_some());
        let active = choose_context_caret(document.clone_range(), None, None, &document).unwrap();
        assert!(active.position_known, "a real active caret works even with zero selection ranges");
        let selected = choose_context_caret(None, document.clone_range(), Some(false), &document).unwrap();
        assert!(selected.position_known);
        let unknown = choose_context_caret(None, document.clone_range(), None, &document).unwrap();
        assert!(!unknown.position_known, "selection read failure is unknown");
    }
}

#[cfg(test)]
mod bounded_context_tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    struct Range {
        value: Rc<Vec<char>>,
        start: Cell<usize>,
        end: Cell<usize>,
        unit: usize,
        change_end: bool,
        calls: Rc<RefCell<Vec<(&'static str, i32)>>>,
        failure: Option<usize>,
    }
    impl Range {
        fn operation(&self, name: &'static str, count: i32) -> Option<()> {
            let mut calls = self.calls.borrow_mut();
            calls.push((name, count));
            (self.failure != Some(calls.len())).then_some(())
        }
        fn point(&self, endpoint: TextEndpoint) -> usize {
            match endpoint { TextEndpoint::Start => self.start.get(), TextEndpoint::End => self.end.get() }
        }
        fn copy(&self) -> Self {
            Self { value: self.value.clone(), start: Cell::new(self.start.get()), end: Cell::new(self.end.get()), unit: self.unit,
                change_end: self.change_end, calls: self.calls.clone(), failure: self.failure }
        }
    }
    impl ContextRange for Range {
        fn clone_range(&self) -> Option<Self> {
            self.operation("clone", 0)?;
            Some(self.copy())
        }
        fn set_endpoint(&self, endpoint: TextEndpoint, other: &Self, target: TextEndpoint) -> Option<()> {
            self.operation("set", 0)?;
            match endpoint { TextEndpoint::Start => self.start.set(other.point(target)), TextEndpoint::End => self.end.set(other.point(target)) }
            // UIA moves the opposite endpoint too when the moved endpoint crosses it.
            if self.start.get() > self.end.get() {
                match endpoint {
                    TextEndpoint::Start => self.end.set(self.start.get()),
                    TextEndpoint::End => self.start.set(self.end.get()),
                }
            }
            Some(())
        }
        fn text(&self, max_length: i32) -> Option<RangeText> {
            self.operation("text", max_length)?;
            assert!(max_length > 0, "provider received an unbounded/invalid read: {max_length}");
            let raw: Vec<u16> = self.value[self.start.get()..self.end.get()].iter()
                .flat_map(|c| { let mut buf = [0; 2]; c.encode_utf16(&mut buf).to_vec() })
                .take(max_length as usize).collect();
            decode_range_text(&raw, max_length as usize)
        }
        fn move_start(&self, characters: i32) -> Option<i32> {
            self.operation("characters", characters)?;
            assert!(characters < 0);
            self.start.set(self.start.get().saturating_sub(characters.unsigned_abs() as usize * self.unit));
            if self.change_end { self.end.set(self.end.get().saturating_sub(1)); }
            Some(characters)
        }
        fn compare_endpoint(&self, endpoint: TextEndpoint, other: &Self, target: TextEndpoint) -> Option<i32> {
            self.operation("compare", 0)?;
            Some(match self.point(endpoint).cmp(&other.point(target)) { std::cmp::Ordering::Less => -1, std::cmp::Ordering::Equal => 0, std::cmp::Ordering::Greater => 1 })
        }
    }
    fn ranges(outside: &str, before: &str, after: &str, unit: usize) -> (Range, Range) {
        let value: Rc<Vec<char>> = Rc::new(format!("{outside}{before}{after}").chars().collect());
        let start = outside.chars().count();
        let document = Range { end: Cell::new(value.len()), value, start: Cell::new(start), unit, change_end: false, calls: Rc::default(), failure: None };
        let caret = document.copy();
        caret.start.set(start + before.chars().count());
        caret.end.set(caret.start.get());
        (document, caret)
    }

    #[test]
    fn short_fields_keep_existing_ranges_and_use_only_positive_text_limits() {
        let (document, caret) = ranges("outside", "Привет 🦙", " потом", 1);
        assert_eq!(read_context(&document, &caret), Some(("Привет 🦙".into(), " потом".into())));
        assert_eq!(*document.calls.borrow(), [("compare", 0), ("compare", 0), ("clone", 0), ("set", 0), ("clone", 0), ("set", 0), ("text", 32001), ("text", 2001)]);
    }

    #[test]
    fn an_outside_or_stale_caret_cannot_extend_the_chosen_field_range() {
        let (document, caret) = ranges("outside", "real input", " following", 1);
        for position in [0, document.start.get() - 1, document.end.get() + 1] {
            caret.start.set(position); caret.end.set(position);
            document.calls.borrow_mut().clear();
            assert_eq!(read_context(&document, &caret), None);
            assert!(!document.calls.borrow().iter().any(|(op, _)| *op == "text"));
        }
    }

    #[test]
    fn an_outside_active_caret_does_not_hide_the_valid_selected_caret() {
        let (document, selected) = ranges("outside", "real input", "", 1);
        let active = selected.copy(); active.start.set(document.end.get()+1); active.end.set(active.start.get());
        let chosen = choose_context_caret(Some(active),Some(selected.copy()),Some(true),&document).unwrap();
        assert!(chosen.position_known);
        assert_eq!(chosen.range.compare_endpoint(TextEndpoint::End,&selected,TextEndpoint::End),Some(0));
    }

    #[test]
    fn classic_console_collapsed_child_range_preserves_real_after_caret_rows() {
        use writepilot_core::agent::{Agent, Screen, detect};
        for typed in ["please write a short note", ""] {
            let placeholder = if typed.is_empty() { "Try edit a file" } else { "" };
            let before = format!("{:120}\r\n{:120}\r\n{}❯\u{a0}{typed}",
                "Claude Code", "", "─".repeat(120));
            let after = format!("{placeholder:width$}\r\n{}{:120}\r\n{:120}",
                "─".repeat(120), "  ⏵⏵ auto mode on (shift+tab to cycle)", "[in] 0:claude*",
                width = 120 - 2 - typed.chars().count());
            let (document, caret) = ranges("", &before, &after, 1);
            let own = document.copy();
            own.end.set(own.start.get());
            let (chosen, bounds) = choose_context_document(Some(own), true, || Some(document)).unwrap();
            let actual = read_context(&chosen, &caret).unwrap();
            assert_eq!(actual, (before, after), "a successful empty child range is not the console screen");
            assert_eq!(bounds, "document");
            let screen = Screen::from_console_text(&(actual.0.clone() + &actual.1), actual.0.chars().count(), None);
            let prompt = detect(&screen).expect("real lower rule and footer confirm the prompt");
            assert_eq!(prompt.agent, Agent::ClaudeCode);
            assert_eq!(prompt.before, typed);
            assert_eq!(prompt.after, "");
        }
    }

    #[test]
    fn ordinary_child_range_stays_field_bounded_and_does_not_read_outer_document() {
        let (own, caret) = ranges("unrelated outer document", "before", "after", 1);
        let (chosen, bounds) = choose_context_document(Some(own), false, || panic!("must keep field scope")).unwrap();
        assert_eq!(bounds, "field");
        assert_eq!(read_context(&chosen, &caret), Some(("before".into(), "after".into())));
        let (empty, caret) = ranges("outside", "", "", 1);
        let (chosen, bounds) = choose_context_document(Some(empty), false, || panic!("an empty field is still a field")).unwrap();
        assert_eq!(bounds, "field");
        assert_eq!(read_context(&chosen, &caret), Some((String::new(), String::new())));
    }

    #[test]
    fn failed_console_document_does_not_fall_back_to_a_misleading_child_range() {
        let (own, _) = ranges("", "", "", 1);
        assert!(choose_context_document(Some(own), true, || None).is_none());
        let (document, caret) = ranges("", "before", "after", 1);
        let (chosen, bounds) = choose_context_document(None, false, || Some(document)).unwrap();
        assert_eq!(bounds, "document");
        assert_eq!(read_context(&chosen, &caret), Some(("before".into(), "after".into())));
    }

    #[test]
    fn window_memory_requires_explicit_complete_context_not_a_short_retry_tail() {
        let (document, caret) = ranges("", "Thanks for the quick", "", 1);
        assert!(read_context_proven(&document, &caret).unwrap().2);
        let (document, caret) = ranges("", &format!("{}TAIL", "x".repeat(40_000)), "", 3);
        let (before, _, complete) = read_context_proven(&document, &caret).unwrap();
        assert!(before.chars().count() < 16000, "coarse provider yields a short truncated tail");
        assert!(!complete);
        let (document, caret) = ranges("", "Thanks for the quick", &"z".repeat(2500), 1);
        assert!(!read_context_proven(&document, &caret).unwrap().2);
    }

    #[test]
    fn long_context_is_the_unicode_tail_at_the_existing_caret_not_a_document_prefix() {
        let before = format!("STALE{}{}", "x".repeat(40_000), "🦙".repeat(16_000));
        let (document, caret) = ranges("outside", &before, "after", 1);
        assert_eq!(read_context(&document, &caret), Some(("🦙".repeat(16_000), "after".into())));
        assert!(document.calls.borrow().iter().filter(|(op, _)| *op == "text").all(|(_, limit)| *limit <= 32001));
    }

    #[test]
    fn coarsened_character_units_retry_from_the_same_end_and_stay_inside_the_field() {
        let before = format!("{}TAIL", "x".repeat(40_000));
        let (document, caret) = ranges(&"OUTSIDE".repeat(20_000), &before, "after", 3);
        let (read, after) = read_context(&document, &caret).unwrap();
        assert!(before.ends_with(&read) && read.ends_with("TAIL") && read.chars().count() <= 16000);
        assert!(!read.contains("OUTSIDE"));
        assert_eq!(after, "after");
        assert!(document.calls.borrow().iter().filter(|(op, _)| *op == "characters").count() > 1);
        assert!(document.calls.borrow().windows(5).any(|calls| calls.iter().map(|(op, _)| *op).eq(["characters", "compare", "set", "compare", "text"])), "an overshooting start is clamped before any tail text is read");
    }

    #[test]
    fn persistently_coarse_units_or_a_changed_end_fail_closed() {
        let before = "x".repeat(100_000);
        let (document, caret) = ranges("", &before, "after", 50_000);
        assert_eq!(read_context(&document, &caret), None);
        assert!(document.calls.borrow().len() < 50, "retries must be bounded");
        let (mut document, caret) = ranges("", &before, "after", 1);
        document.change_end = true;
        assert_eq!(read_context(&document, &caret), None);
    }

    #[test]
    fn truncated_object_placeholders_do_not_turn_unknown_after_text_into_empty() {
        let after = format!("{}REAL TEXT", "\u{fffc}".repeat(2001));
        let (document, caret) = ranges("", "before", &after, 1);
        assert_eq!(read_context(&document, &caret), None);
        let after = format!("{}{}REAL TEXT", "🦙".repeat(1000), "\u{fffc}".repeat(20));
        let (document, caret) = ranges("", "before", &after, 1);
        assert_eq!(read_context(&document, &caret), Some(("before".into(), "🦙".repeat(1000))));
    }

    #[test]
    fn emptiness_uses_one_unit_and_keeps_provider_failure_unknown() {
        for (text, expected) in [("", true), ("🦙", false), ("\u{fffc}", false)] {
            let (document, _) = ranges("", text, "", 1);
            assert_eq!(range_is_empty(&document), Some(expected));
            assert_eq!(*document.calls.borrow(), [("text", 1)]);
        }
        let (mut document, _) = ranges("", "nonempty", "", 1);
        document.failure = Some(1);
        assert_eq!(range_is_empty(&document), None);
    }

    #[test]
    fn selection_and_line_limits_read_one_sentinel_instead_of_the_whole_range() {
        for limit in [MAX_SELECTED_UTF16, MAX_LINE_BEFORE_UTF16] {
            let full = "🦙".repeat(limit / 2);
            let (document, _) = ranges("", &full, "", 1);
            assert_eq!(complete_range_text(&document, limit), Some(full.clone()));
            assert_eq!(*document.calls.borrow(), [("text", (limit + 1) as i32)]);
            let (document, _) = ranges("", &format!("{full}{}", "X".repeat(50_000)), "", 1);
            assert_eq!(complete_range_text(&document, limit), None);
            assert_eq!(*document.calls.borrow(), [("text", (limit + 1) as i32)]);
        }
    }

    #[test]
    fn every_failed_operation_in_tail_retry_propagates_unknown() {
        let before = "x".repeat(40_000);
        let (document, caret) = ranges(&"outside".repeat(20_000), &before, "after", 3);
        assert!(read_context(&document, &caret).is_some());
        let operations = document.calls.borrow().len();
        for failure in 1..=operations {
            let (mut document, caret) = ranges(&"outside".repeat(20_000), &before, "after", 3);
            document.failure = Some(failure);
            assert_eq!(read_context(&document, &caret), None, "operation {failure}");
        }
    }

    #[test]
    fn clipped_surrogate_is_not_counted_as_a_real_character_after_object_removal() {
        let after = format!("{}\u{fffc}\u{fffc}🦙AFTER", "🦙".repeat(999));
        let (document, caret) = ranges("", "before", &after, 1);
        assert_eq!(read_context(&document, &caret), None);
        let after = format!("{}\u{fffc}\u{fffc}\u{fffd}AFTER", "🦙".repeat(999));
        let (document, caret) = ranges("", "before", &after, 1);
        assert_eq!(read_context(&document, &caret), Some(("before".into(), format!("{}\u{fffd}", "🦙".repeat(999)))));
        let (document, caret) = ranges("", &"🦙".repeat(40_000), "after", 1);
        assert_eq!(read_context(&document, &caret), Some(("🦙".repeat(16_000), "after".into())));
    }
}

/// Split field text at a UTF-16 caret offset and retain only the nearby context.
pub fn context_at_utf16_offset(text: &str, offset: usize) -> (String, String) {
    let mut units = 0usize;
    let mut split = text.len();
    for (byte, ch) in text.char_indices() {
        if units >= offset {
            split = byte;
            break;
        }
        let next = units.saturating_add(ch.len_utf16());
        if offset < next {
            split = byte;
            break;
        }
        units = next;
    }
    context_windows(&text[..split], &text[split..])
}

/// Remove UIA's embedded-object placeholder and translate a UTF-16 offset in
/// the original text to the corresponding offset in the cleaned text.
pub fn remove_object_replacement_characters(text: &str) -> String {
    text.chars().filter(|&ch| ch != '\u{FFFC}').collect()
}

pub fn clean_text_and_utf16_offset(text: &str, offset: usize) -> (String, usize) {
    let mut clean_offset = 0;
    let mut units = 0;
    for ch in text.chars() {
        if units >= offset {
            break;
        }
        let next = units + ch.len_utf16();
        if offset < next {
            break;
        }
        if ch != '\u{FFFC}' {
            clean_offset += ch.len_utf16();
        }
        units = next;
    }
    (remove_object_replacement_characters(text), clean_offset)
}

#[cfg(test)]
mod context_tests {
    use super::*;

    #[test]
    fn selection_is_retained_only_for_bounded_synonym_phrases() {
        assert_eq!(selection_for_suggestions("quick fox").as_deref(), Some("quick fox"));
        assert_eq!(selection_for_suggestions("a very quick brown fox"), None);
        assert_eq!(selection_for_suggestions(&"я".repeat(257)), None);
        assert_eq!(selection_for_suggestions("line\nbreak"), None);
    }

    #[test]
    fn element_metadata_is_short_and_contains_no_control_characters() {
        let value = format!("AI\nChat{}", "x".repeat(200));
        let result = bounded_element_metadata(&value);
        assert_eq!(result.chars().count(), MAX_ELEMENT_METADATA_CHARS);
        assert!(!result.chars().any(char::is_control));
        assert!(result.starts_with("AIChat"));
    }

    #[test]
    fn browser_edit_signals_distinguish_single_line_search_and_multiline() {
        let input = edit_signals("Chrome", Some(50004), "edit", "", "", None);
        assert_eq!(input.single_line, Some(true));
        assert!(!input.search);

        let search = edit_signals("Chrome", Some(50004), "edit", "searchbox", "", None);
        assert_eq!(search.single_line, Some(true));
        assert!(search.search);

        let multiline = edit_signals("Chrome", Some(50004), "edit", "", "multiline=true", None);
        assert_eq!(multiline.single_line, Some(false));
    }

    #[test]
    fn localized_search_control_is_detected_without_an_aria_role() {
        let search = edit_signals("Qt", None, "search box", "", "", None);
        assert_eq!(search.single_line, None);
        assert!(search.search);
    }

    #[test]
    fn only_browsers_infer_single_line_without_explicit_multiline() {
        assert_eq!(
            edit_signals("Qt", Some(50004), "edit", "", "", None).single_line,
            None
        );
        assert_eq!(
            edit_signals("Chrome", Some(50004), "edit", "", "", None).single_line,
            Some(true)
        );
        assert_eq!(
            edit_signals("Gecko", Some(50004), "edit", "", "", None).single_line,
            Some(true)
        );
    }

    #[test]
    fn explicit_win32_multiline_style_sets_single_line_signal() {
        assert_eq!(
            edit_signals("", Some(50004), "edit", "", "", Some(false)).single_line,
            Some(true)
        );
        assert_eq!(
            edit_signals("", Some(50004), "edit", "", "", Some(true)).single_line,
            Some(false)
        );
    }

    #[test]
    fn password_manager_detection_uses_core_application_list() {
        assert!(is_password_manager("KeePassXC.exe"));
        assert!(is_password_manager("1Password.exe"));
        assert!(!is_password_manager("notepad.exe"));
    }

    #[test]
    fn only_os_verified_console_screen_can_resolve_unsupported_password_flag() {
        assert!(!protected_field(None, true, true));
        assert!(protected_field(None, true, false));
        assert!(protected_field(None, false, true));
        assert!(protected_field(Some(true), true, true));
        assert!(!protected_field(Some(false), false, false));
    }

    #[test]
    fn readonly_values_and_noneditable_documents_are_not_replacement_targets() {
        assert!(non_editable_target(true, false, true, None));
        assert!(non_editable_target(false, true, false, None));
        assert!(!non_editable_target(false, true, true, None));
        assert!(!non_editable_target(false, false, false, None));
    }

    fn observed_console() -> ConsoleInput<'static> {
        ConsoleInput { app:"powershell.exe", native_class:"ConsoleWindowClass", automation_id:"Text Area",
            password:Some(false), text_pattern:true, runtime_id:Some(&[42, 123, 4, -1]) }
    }

    #[test]
    fn classic_console_text_area_can_receive_typing_without_a_value_pattern() {
        // In Windows Sandbox a real ReadLine accepts physical input and moves the caret,
        // while this generic Document rule wrongly produced read_only=true and NoAccess.
        assert!(!non_editable_target(false, true, false, Some(observed_console())));
    }

    #[test]
    fn console_exception_rejects_readonly_password_and_unconfirmed_native_targets() {
        let console=observed_console();
        assert!(non_editable_target(true,true,false,Some(console)));
        assert!(non_editable_target(false,true,false,None));
        for other in [
            ConsoleInput{app:"unknown.exe",..console},
            ConsoleInput{app:"KeePassXC.exe",..console},
            ConsoleInput{native_class:"Chrome_WidgetWin_1",..console},
            ConsoleInput{native_class:"ConsoleWindowClassOther",..console},
            ConsoleInput{automation_id:"other document",..console},
            ConsoleInput{password:None,..console},
            ConsoleInput{password:Some(true),..console},
            ConsoleInput{text_pattern:false,..console},
            ConsoleInput{runtime_id:None,..console},
            ConsoleInput{runtime_id:Some(&[]),..console},
        ] {
            assert!(non_editable_target(false,true,false,Some(other)));
        }
    }

    #[test]
    fn splits_field_text_at_utf16_caret_and_trims_each_side() {
        let text = format!("{}😀{}", "x".repeat(16_002), "y".repeat(1002));
        let caret = utf16_len(&"x".repeat(16_002));
        let (before, after) = context_at_utf16_offset(&text, caret);

        assert_eq!(before.chars().count(), 16_000);
        assert!(before.chars().all(|ch| ch == 'x'));
        assert_eq!(after, "😀".to_string() + &"y".repeat(999));
    }

    #[test]
    fn clamps_utf16_caret_offsets_without_splitting_surrogate_pairs() {
        assert_eq!(
            context_at_utf16_offset("a😀b", 2),
            ("a".into(), "😀b".into())
        );
        assert_eq!(
            context_at_utf16_offset("a😀b", usize::MAX),
            ("a😀b".into(), "".into())
        );
    }

    #[test]
    fn removes_object_placeholders_and_recalculates_utf16_offset() {
        assert_eq!(
            clean_text_and_utf16_offset("a\u{FFFC}😀b", 3),
            ("a😀b".into(), 1)
        );
    }
}
fn last_chars(s: &str, n: usize) -> String {
    let count = s.chars().count();
    s.chars().skip(count.saturating_sub(n)).collect()
}
fn first_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

pub fn is_current_read(read_seq: u64, last_focus_seq: u64) -> bool {
    read_seq >= last_focus_seq
}

pub fn parse_hkl_ime(hkl: usize) -> bool {
    (((hkl >> 16) as u16) & 0xF000) == 0xE000
}

/// UIA text ranges and offsets use UTF-16 code units, not Rust scalar values.
pub fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// An explicit nonempty ValuePattern wins over the provider's name/range ambiguity. When ValuePattern
/// is unavailable, retain the collapsed-selection workaround for name-only UIA ranges.
pub fn name_only_text_is_empty(
    range_text: &str,
    name: &str,
    value_is_empty: Option<bool>,
    collapsed_selection: bool,
) -> bool {
    !name.is_empty()
        && range_text == name
        && value_is_empty.unwrap_or(collapsed_selection)
}

#[cfg(any(windows, test))]
fn name_only_text_with_value(range_text: &str, name: &str, collapsed_selection: bool, read_value: impl FnOnce() -> Option<bool>) -> bool {
    if name.is_empty() || range_text != name { return false; }
    name_only_text_is_empty(range_text, name, read_value(), collapsed_selection)
}

pub fn normalize_caret_rect(element: Rect, candidate: Rect, has_selection: bool) -> Option<Rect> {
    let element_width = element.right.saturating_sub(element.left);
    let width = candidate.right.saturating_sub(candidate.left);
    if element_width <= 0 || width < 0 {
        return None;
    }
    if i64::from(width) * 4 <= i64::from(element_width) {
        return Some(candidate);
    }
    has_selection.then_some(Rect {
        left: candidate.right,
        top: candidate.top,
        right: candidate.right.saturating_add(1),
        bottom: candidate.bottom,
    })
}

/// `CompareEndpoints` reports zero when both endpoints refer to the same position.
pub fn endpoints_match(comparison: Option<i32>) -> bool {
    comparison == Some(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaretCandidate {
    pub rect: Rect,
    pub inside_element: bool,
    pub credible: bool,
}
pub fn best_caret(
    uia: Option<CaretCandidate>,
    msaa: Option<CaretCandidate>,
    gui: Option<CaretCandidate>,
) -> Option<(CaretCandidate, Level)> {
    [
        (uia, Level::Uia),
        (msaa, Level::Msaa),
        (gui, Level::GetGuiThreadInfo),
    ]
    .into_iter()
    .find_map(|(candidate, level)| {
        candidate
            .filter(|c| c.credible && c.inside_element)
            .map(|c| (c, level))
    })
}

/// Stable, process-independent hash for UIA RuntimeId integer vectors.
pub fn hash_runtime_id(id: &[i32]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for byte in (id.len() as u64)
        .to_le_bytes()
        .into_iter()
        .chain(id.iter().flat_map(|n| n.to_le_bytes()))
    {
        h ^= u64::from(byte);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

#[cfg(any(windows, test))]
fn spot_point_is_occupied(control_type: Option<i32>, is_target: bool) -> bool {
    const INTERACTIVE_TYPES: &[i32] = &[
        50000, 50002, 50003, 50004, 50005, 50007, 50011, 50013, 50016, 50019, 50024, 50027,
        50031,
    ];
    is_target || control_type.is_some_and(|kind| INTERACTIVE_TYPES.contains(&kind))
}

/// Check whether the rectangle is free of interactive UI Automation elements in the target window.
/// A failed UIA query or timeout is treated as occupied.
pub fn spot_is_free(rect: Rect, field: &Target) -> bool {
    #[cfg(windows)]
    {
        windows_impl::spot_is_free(rect, field)
    }
    #[cfg(not(windows))]
    {
        let _ = (rect, field);
        false
    }
}

pub struct FieldReader {
    tx: Sender<Request>,
    quiet: Mutex<bool>,
}
/// Messages produced by [`FieldReader::start_with_events`].
#[derive(Debug, Clone, PartialEq)]
pub enum FieldEvent {
    Reading(Reading),
    /// Foreground/logical focus changed. Sent before UIA lookup even when it yields no Reading.
    FocusChanged { seq: u64 },
    WindowMoving,
    WindowMoveEnded,
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MoveInput {
    Start,
    MinimizeStart,
    End,
    Location,
}
#[cfg(any(windows, test))]
#[derive(Debug, Default)]
struct MoveState {
    moving: bool,
    location_deadline_ms: Option<u64>,
}
#[cfg(any(windows, test))]
impl MoveState {
    fn input(&mut self, input: MoveInput, now_ms: u64) -> Vec<bool> {
        match input {
            MoveInput::Start | MoveInput::MinimizeStart => {
                self.location_deadline_ms = None;
                if std::mem::replace(&mut self.moving, true) { Vec::new() } else { vec![true] }
            }
            MoveInput::End => {
                self.location_deadline_ms = None;
                if std::mem::replace(&mut self.moving, false) { vec![false] } else { Vec::new() }
            }
            MoveInput::Location => {
                let began = !self.moving;
                self.moving = true;
                if began || self.location_deadline_ms.is_some() {
                    self.location_deadline_ms = Some(now_ms.saturating_add(150));
                }
                if began { vec![true] } else { Vec::new() }
            }
        }
    }
    fn tick(&mut self, now_ms: u64) -> Vec<bool> {
        if self.location_deadline_ms.is_some_and(|deadline| deadline <= now_ms) {
            self.location_deadline_ms = None;
            if std::mem::replace(&mut self.moving, false) { return vec![false]; }
        }
        Vec::new()
    }
}
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WindowPlacement {
    window: isize,
    owner: (u32, u32),
    outer: Rect,
    client: Rect,
    dpi: u32,
    visible: bool,
    minimized: bool,
}

#[cfg(any(windows, test))]
fn same_window_placement(before: Option<WindowPlacement>, after: Option<WindowPlacement>) -> bool {
    before.is_some() && before == after
}

#[cfg(any(windows, test))]
fn is_window_object(object_id: i32, child_id: i32) -> bool {
    const OBJID_WINDOW: i32 = 0;
    const CHILDID_SELF: i32 = 0;
    object_id == OBJID_WINDOW && child_id == CHILDID_SELF
}
#[cfg(any(windows, test))]
fn is_top_level_location(hwnd: isize, root: isize, foreground: isize) -> bool {
    hwnd != 0 && hwnd == root && root == foreground
}
#[cfg(any(windows, test))]
fn is_foreground_focus_event(hwnd: isize, root: isize, foreground: isize, foreground_event: bool) -> bool {
    hwnd != 0 && foreground != 0 && if foreground_event { hwnd == foreground } else { root == foreground }
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy)]
enum ReadWake {
    Focus = 1,
    Location = 2,
    Text = 4,
}

#[cfg(any(windows, test))]
fn should_wake_read(quiet: bool, source: ReadWake) -> bool {
    !quiet || matches!(source, ReadWake::Focus)
}

#[test]
fn quiet_mode_keeps_focus_reads_and_suppresses_background_refreshes() {
    for source in [ReadWake::Focus, ReadWake::Location, ReadWake::Text] {
        assert!(should_wake_read(false, source));
    }
    assert!(should_wake_read(true, ReadWake::Focus));
    assert!(!should_wake_read(true, ReadWake::Location));
    assert!(!should_wake_read(true, ReadWake::Text));
}

#[cfg(any(windows, test))]
fn focused_element_belongs_to_foreground(
    element_pid: u32,
    focus_pid: u32,
    foreground_pid: u32,
    native_root: Option<isize>,
    foreground: isize,
) -> bool {
    foreground != 0
        && ((element_pid != 0 && (element_pid == focus_pid || element_pid == foreground_pid))
            || native_root == Some(foreground))
}
enum Request {
    Now,
    AfterKey,
    Compatibility(Vec<String>),
    Quiet(bool),
    Stop,
}
impl FieldReader {
    pub fn start() -> (FieldReader, Receiver<Reading>) {
        let (tx, rx) = mpsc::channel();
        let (out, readings) = mpsc::channel();
        thread::Builder::new()
            .name("writepilot-field-mta".into())
            .spawn(move || worker(rx, Output::Readings(out), None))
            .expect("field reader thread");
        (FieldReader { tx, quiet: Mutex::new(false) }, readings)
    }
    /// Start the reader with typed movement signals on the same output channel as readings.
    pub fn start_with_events() -> (FieldReader, Receiver<FieldEvent>) {
        Self::start_events(None)
    }
    /// A diagnostic reader bound before text queries to one process/window.
    /// A focus change outside that native/UIA subtree produces no field read.
    pub fn start_scoped_with_events(pid: u32, foreground: isize) -> (FieldReader, Receiver<FieldEvent>) {
        Self::start_events(Some((pid, foreground)))
    }
    fn start_events(scope: Option<(u32, isize)>) -> (FieldReader, Receiver<FieldEvent>) {
        let (tx, rx) = mpsc::channel();
        let (out, events) = mpsc::channel();
        thread::Builder::new()
            .name("writepilot-field-mta".into())
            .spawn(move || worker(rx, Output::Events(out), scope))
            .expect("field reader thread");
        (FieldReader { tx, quiet: Mutex::new(false) }, events)
    }
    pub fn read_now(&self) {
        let _ = self.tx.send(Request::Now);
    }
    pub fn read_after_key(&self) {
        let _ = self.tx.send(Request::AfterKey);
    }
    /// Set `.exe` names for which field-reading fallbacks are enabled.
    pub fn set_compatibility(&self, applications: Vec<String>) {
        let _ = self.tx.send(Request::Compatibility(applications));
    }
    /// Suppress background geometry and text refreshes while there is no readable field.
    pub fn set_quiet(&self, quiet: bool) {
        let mut current = self.quiet.lock().unwrap_or_else(|error| error.into_inner());
        if *current != quiet {
            *current = quiet;
            let _ = self.tx.send(Request::Quiet(quiet));
        }
    }
}
impl Drop for FieldReader {
    fn drop(&mut self) {
        let _ = self.tx.send(Request::Stop);
    }
}

enum Output {
    Readings(Sender<Reading>),
    Events(Sender<FieldEvent>),
}
impl Output {
    fn reading(&self, reading: Reading) {
        match self {
            Self::Readings(tx) => { let _ = tx.send(reading); }
            Self::Events(tx) => { let _ = tx.send(FieldEvent::Reading(reading)); }
        }
    }
    #[cfg(windows)]
    fn focus_changed(&self, seq: u64) {
        if let Self::Events(tx) = self { let _ = tx.send(FieldEvent::FocusChanged { seq }); }
    }
    #[cfg(windows)]
    fn movement(&self, moving: bool) {
        if let Self::Events(tx) = self {
            let event = if moving { FieldEvent::WindowMoving } else { FieldEvent::WindowMoveEnded };
            let _ = tx.send(event);
        }
    }
}
#[cfg(windows)]
fn flush_field_events(out: &Output, seq: &mut u64) {
    if windows_impl::take_focus_changed() {
        *seq += 1;
        out.focus_changed(*seq);
    }
    for moving in windows_impl::take_movement_events() {
        out.movement(moving);
    }
}
fn worker(rx: Receiver<Request>, out: Output, scope: Option<(u32, isize)>) {
    #[cfg(windows)]
    let Some(mut platform) = windows_impl::ComApartment::initialize() else {
        return;
    };
    #[cfg(not(windows))]
    let mut platform = ();
    let start = Instant::now();
    let mut seq = 0u64;
    let mut pending = Vec::<Instant>::new();
    let mut compatibility = Vec::<String>::new();
    #[cfg(windows)]
    let mut quiet = false;
    loop {
        let wait = pending
            .iter()
            .map(|at| at.saturating_duration_since(Instant::now()))
            .min()
            .unwrap_or(Duration::from_millis(20))
            .min(Duration::from_millis(20));
        match rx.recv_timeout(wait) {
            Ok(Request::Stop) => break,
            Ok(Request::Compatibility(applications)) => compatibility = applications,
            Ok(Request::Quiet(requested)) => {
                #[cfg(windows)]
                {
                    if quiet && !requested {
                        windows_impl::discard_background_read_wakes();
                    }
                    quiet = requested;
                }
                #[cfg(not(windows))]
                let _ = requested;
            }
            Ok(Request::Now) => {
                #[cfg(windows)]
                windows_impl::pump_events();
                #[cfg(windows)]
                flush_field_events(&out, &mut seq);
                pending.clear();
                seq += 1;
                if let Some(r) = read(&mut platform, seq, start.elapsed().as_millis() as u64, &compatibility, scope) {
                    out.reading(r);
                }
            }
            Ok(Request::AfterKey) => {
                #[cfg(windows)]
                windows_impl::pump_events();
                #[cfg(windows)]
                flush_field_events(&out, &mut seq);
                pending.clear();
                pending.push(Instant::now() + Duration::from_millis(25));
                pending.push(Instant::now() + Duration::from_millis(100));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                #[cfg(windows)]
                windows_impl::pump_events();
                #[cfg(windows)]
                flush_field_events(&out, &mut seq);
                let now = Instant::now();
                let mut due = Vec::new();
                pending.retain(|at| {
                    if *at <= now {
                        due.push(());
                        false
                    } else {
                        true
                    }
                });
                for _ in due {
                    seq += 1;
                    if let Some(r) = read(&mut platform, seq, start.elapsed().as_millis() as u64, &compatibility, scope) {
                        out.reading(r);
                    }
                }
                #[cfg(windows)]
                {
                    if windows_impl::has_pending_event(quiet) {
                        seq += 1;
                        if let Some(r) =
                            read(&mut platform, seq, start.elapsed().as_millis() as u64, &compatibility, scope)
                        {
                            out.reading(r);
                        }
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}
#[cfg(not(windows))]
fn read(_platform: &mut (), _seq: u64, _at_ms: u64, _compatibility: &[String], _scope: Option<(u32,isize)>) -> Option<Reading> {
    None
}
#[cfg(windows)]
fn read(platform: &mut windows_impl::ComApartment, seq: u64, at_ms: u64, compatibility: &[String], scope: Option<(u32,isize)>) -> Option<Reading> {
    windows_impl::read(platform, seq, at_ms, compatibility, scope)
}

#[cfg(windows)]
mod windows_impl;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_focus_or_foreground_process_without_a_native_ancestor() {
        assert!(focused_element_belongs_to_foreground(1, 1, 2, None, 10));
        assert!(focused_element_belongs_to_foreground(2, 1, 2, None, 10));
    }

    #[test]
    fn accepts_cross_process_element_rooted_in_the_foreground_window() {
        assert!(focused_element_belongs_to_foreground(3, 1, 2, Some(10), 10));
    }

    #[test]
    fn rejects_stale_focus_from_another_window() {
        assert!(!focused_element_belongs_to_foreground(3, 1, 2, Some(20), 10));
    }

    #[test]
    fn rejects_cross_process_element_without_a_native_ancestor() {
        assert!(!focused_element_belongs_to_foreground(3, 1, 2, None, 10));
    }

    #[test]
    fn dpi_anchor_prefers_caret_point_then_element_bounds() {
        let caret = Rect {
            left: 920,
            top: 1030,
            right: 921,
            bottom: 1050,
        };
        let element = Rect {
            left: 893,
            top: -2048,
            right: 2304,
            bottom: 1958,
        };
        assert_eq!(
            dpi_anchor(Some(caret), Some(element)),
            Some(DpiAnchor::CaretPoint { x: 920, y: 1030 })
        );
        assert_eq!(
            dpi_anchor(None, Some(element)),
            Some(DpiAnchor::Element(Rect {
                left: 893,
                top: -2048,
                right: 2304,
                bottom: 1958,
            }))
        );
        assert_eq!(dpi_anchor(None, None), None);
    }

    #[test]
    fn only_focus_events_in_the_current_foreground_invalidate_the_reading() {
        assert!(is_foreground_focus_event(10, 10, 10, true));
        assert!(is_foreground_focus_event(11, 10, 10, false));
        assert!(!is_foreground_focus_event(20, 20, 10, true));
        assert!(!is_foreground_focus_event(21, 20, 10, false));
        assert!(!is_foreground_focus_event(0, 0, 10, false));
        assert!(!is_foreground_focus_event(0, 0, 0, true));
    }
    #[test]
    fn spot_occupancy_uses_literal_uia_control_type_ids() {
        for kind in [
            50000, 50002, 50003, 50004, 50005, 50007, 50011, 50013, 50016, 50019, 50024, 50027,
            50031,
        ] {
            assert!(spot_point_is_occupied(Some(kind), false), "control type {kind}");
        }
        assert!(spot_point_is_occupied(None, true));
        assert!(!spot_point_is_occupied(None, false));
        for kind in [50030, 50033, 50026, 50020, 50021] {
            assert!(
                !spot_point_is_occupied(Some(kind), false),
                "control type {kind} should be free"
            );
        }
    }
    #[test]
    fn location_change_is_filtered_and_debounced_after_quiet() {
        assert!(is_window_object(0, 0));
        assert!(!is_window_object(1, 0));
        assert!(!is_window_object(0, 1));
        let mut state = MoveState::default();
        assert_eq!(state.input(MoveInput::Location, 10), vec![true]);
        assert!(state.tick(159).is_empty());
        assert_eq!(state.input(MoveInput::Location, 100), Vec::<bool>::new());
        assert!(state.tick(249).is_empty());
        assert_eq!(state.tick(250), vec![false]);
    }

    #[test]
    fn duplicate_location_notification_does_not_hide_a_stationary_editor() {
        let bounds = Rect { left: 10, top: 20, right: 500, bottom: 400 };
        let initial = WindowPlacement {
            window: 13,
            owner: (100, 101),
            outer: bounds,
            client: bounds,
            dpi: 96,
            visible: true,
            minimized: false,
        };
        let mut state = MoveState::default();
        for (at, placement) in [(10, initial), (40, initial)] {
            if !same_window_placement(Some(initial), Some(placement)) {
                assert!(state.input(MoveInput::Location, at).is_empty(), "duplicate must not start hiding");
            }
        }
        assert!(state.tick(200).is_empty());

        for changed in [
            WindowPlacement { window: 14, ..initial },
            WindowPlacement { owner: (100, 102), ..initial },
            WindowPlacement { outer: Rect { right: 501, ..bounds }, ..initial },
            WindowPlacement { client: Rect { top: 21, ..bounds }, ..initial },
            WindowPlacement { dpi: 144, ..initial },
            WindowPlacement { visible: false, ..initial },
            WindowPlacement { minimized: true, ..initial },
        ] {
            assert!(!same_window_placement(Some(initial), Some(changed)));
        }
        assert!(!same_window_placement(None, Some(initial)));
        assert!(!same_window_placement(Some(initial), None));
        assert!(!same_window_placement(None, None));
    }

    #[test]
    fn child_location_change_is_not_window_movement() {
        assert!(is_top_level_location(10, 10, 10));
        assert!(!is_top_level_location(11, 10, 10));
        assert!(!is_top_level_location(10, 10, 12));
    }

    #[test]
    fn explicit_move_end_finishes_without_timer_event() {
        let mut state = MoveState::default();
        assert_eq!(state.input(MoveInput::Start, 0), vec![true]);
        assert!(state.input(MoveInput::Location, 10).is_empty());
        assert_eq!(state.input(MoveInput::End, 20), vec![false]);
        assert!(state.tick(200).is_empty());
    }

    #[test]
    fn minimize_start_signals_immediately() {
        let mut state = MoveState::default();
        assert_eq!(state.input(MoveInput::MinimizeStart, 0), vec![true]);
    }

    fn c(left: i32, inside: bool, credible: bool) -> CaretCandidate {
        CaretCandidate {
            rect: Rect {
                left,
                top: 0,
                right: left,
                bottom: 10,
            },
            inside_element: inside,
            credible,
        }
    }
    #[test]
    fn recognizes_only_ime_keyboard_layouts() {
        assert!(!parse_hkl_ime(0x0409));
        assert!(!parse_hkl_ime(0x0409_0409));
        assert!(parse_hkl_ime(0xE001_0411));
        assert!(!parse_hkl_ime(0xF002_0409));
    }
    #[test]
    fn counts_text_range_length_in_utf16_code_units() {
        assert_eq!(utf16_len("a😀б"), 4);
    }
    #[test]
    fn treats_a_field_name_as_empty_text_only_when_the_field_is_empty() {
        assert!(name_only_text_is_empty("ta-dead", "ta-dead", Some(true), false));
        assert!(name_only_text_is_empty("in-empty", "in-empty", None, true));
        assert!(!name_only_text_is_empty(
            "in-emptyx",
            "in-empty",
            Some(true),
            false
        ));
        assert!(!name_only_text_is_empty(
            "in-empty", "in-empty", None, false
        ));
    }
    #[test]
    fn a_known_nonempty_value_equal_to_its_accessible_name_is_real_text() {
        for text in ["Message", "Сообщение 🦙"] {
            for collapsed in [true, false] {
                assert!(!name_only_text_is_empty(text, text, Some(false), collapsed));
            }
        }
    }
    #[test]
    fn current_value_is_queried_only_for_an_actual_name_only_ambiguity() {
        let reads = std::cell::Cell::new(0);
        for (text, name) in [("real document", "Message"), ("", ""), ("", "Message")] {
            assert!(!name_only_text_with_value(text, name, true, || { reads.set(reads.get() + 1); Some(false) }));
        }
        assert_eq!(reads.get(), 0, "normal fields must not fetch an unbounded CurrentValue");
        assert!(!name_only_text_with_value("Message", "Message", true, || { reads.set(reads.get() + 1); Some(false) }));
        assert_eq!(reads.get(), 1);
        assert!(name_only_text_with_value("Message", "Message", true, || None));
        assert!(name_only_text_with_value("Message", "Message", false, || Some(true)));
    }
    #[test]
    fn rejects_element_sized_caret_rectangles_and_uses_selection_end() {
        let element = Rect {
            left: 0,
            top: 0,
            right: 1000,
            bottom: 80,
        };
        let selection = Rect {
            left: 300,
            top: 10,
            right: 577,
            bottom: 30,
        };
        assert_eq!(normalize_caret_rect(element, selection, false), None);
        assert_eq!(
            normalize_caret_rect(element, selection, true),
            Some(Rect {
                left: 577,
                top: 10,
                right: 578,
                bottom: 30,
            })
        );
        let caret = Rect {
            left: 500,
            top: 10,
            right: 502,
            bottom: 30,
        };
        assert_eq!(normalize_caret_rect(element, caret, false), Some(caret));
    }
    #[test]
    fn compares_endpoints_without_treating_unknown_as_equal() {
        assert!(endpoints_match(Some(0)));
        assert!(!endpoints_match(Some(-1)));
        assert!(!endpoints_match(None));
    }
    #[test]
    fn chooses_highest_credible_caret_inside_element() {
        assert_eq!(
            best_caret(
                Some(c(1, false, true)),
                Some(c(2, true, true)),
                Some(c(3, true, true))
            )
            .unwrap()
            .0
            .rect
            .left,
            2
        );
        assert_eq!(best_caret(Some(c(1, true, false)), None, None), None);
    }
    #[test]
    fn rejects_older_reading_sequences() {
        assert!(!is_current_read(3, 4));
        assert!(is_current_read(4, 4));
        assert!(!is_current_read(4, 5));
    }
    #[test]
    fn runtime_id_hash_is_stable_and_sensitive() {
        assert_eq!(hash_runtime_id(&[1, 2, 3]), hash_runtime_id(&[1, 2, 3]));
        assert_ne!(hash_runtime_id(&[1, 2, 3]), hash_runtime_id(&[1, 2, 4]));
    }
    #[test]
    fn target_runtime_id_matches_its_hash() {
        let element_id = vec![1, 2, 3];
        let target = Target {
            foreground: 10,
            focus: 11,
            pid: 12,
            element: hash_runtime_id(&element_id),
            element_id,
        };

        assert_eq!(hash_runtime_id(&target.element_id), target.element);
    }
    #[test]
    fn contexts_are_limited_by_unicode_scalars() {
        let (b, a) = context_windows(
            &format!("{}😀", "ж".repeat(4000)),
            &format!("😀{}", "я".repeat(1000)),
        );
        assert_eq!(b.chars().count(), 4001);
        assert_eq!(b.chars().last(), Some('😀'));
        assert_eq!(a.chars().count(), 1000);
        assert_eq!(a.chars().next(), Some('😀'));
    }
}
