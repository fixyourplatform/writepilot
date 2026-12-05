//! The suggestion window of `crates/overlay` behind [`SuggestionView`]. `overlay` stays a leaf crate: the
//! dependency goes from here to it.
//!
//! [`to_request`] is the one translation of a [`SuggestionFrame`] into an [`overlay::Request`]: the frame is already
//! in physical screen pixels, so rectangles pass as they are and only the font changes shape (UI Automation's name,
//! size in points and COLORREF colour to the window's font). [`to_list_request`] is the same for a [`ListFrame`].
//! The fix of a typo is drawn exactly as a suggestion. The field icon and its clicks pass through
//! as they are.

use crate::{Font, ListFrame, Rect, SuggestionFrame};
use overlay::{FieldFont, ListRequest, ListRow, Request, look};
use writepilot_core::suggest::ListKind;

/// Rendering placement is evidence about pixels, separate from permission to
/// accept the latest command. Keep source metadata alongside its generation.
#[cfg(any(windows, test))]
#[derive(Default)]
pub(crate) struct HintPlacementProof {
    first: u64,
    latest: Option<(u64, SuggestionFrame)>,
}

#[cfg(any(windows, test))]
impl HintPlacementProof {
    pub(crate) fn track(&mut self, generation: u64, frame: &SuggestionFrame) {
        let continues = self.latest.as_ref().is_some_and(|(last, before)| generation > *last && keeps_inline_picture(before, frame));
        if !continues { self.first = generation; }
        self.latest = Some((generation, frame.clone()));
    }

    pub(crate) fn clear(&mut self) { self.latest = None; }

    pub(crate) fn inline(&self, rendered: Option<(u64, crate::PresentationKind)>, placement: Option<crate::Placement>, visible: bool) -> bool {
        self.keeps_on_input(rendered, placement == Some(crate::Placement::Inline), visible)
    }

    /// The visible hint of this lineage may stay while a key reaches the field: the renderer reported its pixels as
    /// unable to cover typed text (`input_safe`: in the line, or a panel clear of the field).
    pub(crate) fn keeps_on_input(&self, rendered: Option<(u64, crate::PresentationKind)>, input_safe: bool, visible: bool) -> bool {
        visible && input_safe
            && self.latest.as_ref().is_some_and(|(last, _)| rendered.is_some_and(|(generation, kind)|
                kind == crate::PresentationKind::Hint && generation >= self.first && generation <= *last))
    }
}

#[cfg(any(windows, test))]
fn keeps_inline_picture(before: &SuggestionFrame, after: &SuggestionFrame) -> bool {
    if before.placement != crate::Placement::Inline || after.placement != crate::Placement::Inline { return false; }
    let mut same = before.clone(); same.text.clone_from(&after.text);
    (same == *after && (before.text.starts_with(&after.text) || after.text.starts_with(&before.text)))
        || same_row_continuation(before, after)
}

#[cfg(any(windows, test))]
fn same_row_continuation(before: &SuggestionFrame, after: &SuggestionFrame) -> bool {
    if before.origin != after.origin || before.field != after.field || before.font != after.font
        || before.font_guessed != after.font_guessed || before.dpi != after.dpi
        || before.pixel_fit != after.pixel_fit || before.line_step != after.line_step
        || before.placement != crate::Placement::Inline || after.placement != crate::Placement::Inline
    { return false; }
    let (Some(old), Some(new), Some((_, prefix)), Some((_, current))) =
        (before.caret, after.caret, &before.line_before, &after.line_before) else { return false; };
    if old.y != new.y || old.h != new.h || old.w != new.w || new.x < old.x { return false; }
    current.strip_prefix(prefix).filter(|typed| !typed.is_empty())
        .is_some_and(|typed| before.text.strip_prefix(typed) == Some(after.text.as_str()))
}

#[cfg(any(windows, test))]
struct PlannedWrap {
    frame: SuggestionFrame,
    #[cfg_attr(not(windows), allow(dead_code))] // The renderer's async channel is Windows-only.
    started: std::time::Instant,
    #[cfg_attr(not(windows), allow(dead_code))]
    reply: std::sync::mpsc::Receiver<Result<overlay::WrapPlan, String>>,
    result: Option<crate::PreviewPreparation>,
    metrics: Option<overlay::WrapPlan>,
}

#[cfg(any(windows, test))]
fn retain_wrap_after_input(plan: Option<PlannedWrap>) -> Option<PlannedWrap> {
    // Pixel clearance revokes presentation, not a completed font measurement.
    // Reuse still needs the exact same-row/source/font proof and measured width.
    // Never carry unfinished work across the native mutation.
    plan.filter(|job| matches!(job.result, Some(crate::PreviewPreparation::Ready { .. })) && job.metrics.is_some())
}

/// The window's font from the field's: `None` unless both name and size are known (then the window draws the mirror
/// panel in the system font).
pub fn field_font(font: &Font) -> Option<FieldFont> {
    match (&font.name, font.points) {
        (Some(name), Some(points)) if !name.is_empty() && points > 0.0 => Some(FieldFont {
            family: name.clone(),
            size_pt: points as f32,
            weight: 400,
            italic: false,
            color: font.color.map(look::from_colorref),
            guessed: false,
        }),
        _ => None,
    }
}

/// A default family guessed for a field without a font: the window takes the size from the field.
fn guessed_font(font: &Font) -> Option<FieldFont> {
    Some(FieldFont {
        family: font.name.clone()?,
        size_pt: 0.0,
        weight: 400,
        italic: false,
        color: font.color.map(look::from_colorref),
        guessed: true,
    })
}

fn font_field_id(origin: &crate::FrameOrigin) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let (foreground, focus, pid) = origin.window;
    if origin.element == 0 || foreground == 0 || focus == 0 || pid == 0 {
        return 0;
    }
    let mut state = DefaultHasher::new();
    (origin.window, origin.element, &origin.app, &origin.class_name).hash(&mut state);
    state.finish()
}

/// The window's request for a frame. Without the field rectangle the caret stands in for it (the mirror panel then
/// sits at the caret); with neither there is nowhere to draw and the answer is `None`.
pub fn to_request(frame: &SuggestionFrame) -> Option<Request> {
    let field = frame.field.or(frame.caret)?;
    Some(Request {
        field_id: font_field_id(&frame.origin),
        text: frame.text.clone(),
        caret: frame.caret,
        field,
        dpi: frame.dpi,
        font: frame.font.as_ref().and_then(|f| if frame.font_guessed { guessed_font(f) } else { field_font(f) }),
        placement: frame.placement,
        line: frame.line,
        line_before: frame.line_before.clone(),
        line_step: frame.line_step,
        pixel_fit: frame.pixel_fit,
        free_lines_below: frame.free_lines_below,
    })
}

/// The list window's request for a frame. Numbered lists (Word Alternatives, Synonyms) lead with the number and show
/// the word; the emoji list leads with the emoji (drawn in colour) and shows its short name. The list hangs under the
/// rectangle the system layer gives at the caret (with a selection, the selection's), or under the field when there
/// is none; with neither, and for an empty list, the answer is `None`.
pub fn to_list_request(frame: &ListFrame) -> Option<ListRequest> {
    let anchor = frame.caret.or(frame.field)?;
    if frame.list.items.is_empty() {
        return None;
    }
    let strip = frame.list.kind == ListKind::Strip;
    let rows = frame
        .list
        .items
        .iter()
        .map(|item| {
            if strip {
                // the label is the place's number, 1, 2, 3… without gaps; the emoji's place is flagged
                let lead = if frame.list.numbered { item.label.clone() } else { String::new() };
                ListRow { lead, main: item.text.clone(), mark: item.mark, emoji: item.emoji }
            } else if frame.list.numbered {
                ListRow { lead: item.label.clone(), main: item.text.clone(), mark: false, emoji: false }
            } else {
                ListRow { lead: item.text.clone(), main: item.label.clone(), mark: false, emoji: false }
            }
        })
        .collect();
    Some(ListRequest {
        rows,
        selected: frame.list.selected.filter(|&i| i < frame.list.items.len()),
        emoji: frame.list.kind == ListKind::Emoji,
        strip,
        anchor,
        dpi: frame.dpi,
        at: if strip { frame.strip_at } else { None },
        ticket: frame.list.ticket,
    })
}

/// What the window drew for a frame, as the geometry log takes it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Drawn {
    /// Rendering diagnostics; no field content or arbitrary error strings.
    pub renderer: Option<&'static str>,
    pub backdrop_available: Option<bool>,
    /// `line`, `wrapped` or `panel`; `None` when nothing was drawn.
    pub mode: Option<&'static str>,
    pub window: Option<Rect>,
    pub panel: Option<Rect>,
    pub baseline_y: Option<i32>,
    /// A field without a font: the family drawn and its width error against the field's text.
    pub guessed_family: Option<String>,
    pub guess_error: Option<f32>,
    /// The baseline fitted to the screen.
    pub fit: Option<overlay::pixel::Outcome>,
    /// The hint's ink in the line, bytes and alpha, and its source.
    pub ink: Option<([u8; 3], f32, &'static str)>,
    /// The drawn hint cannot cover a typed character and stays on input.
    pub input_safe: Option<bool>,
}

/// One line of the geometry log: the field's rectangles and font as read, and where the window put
/// the suggestion. Nothing of the field's text or of the suggestion goes into it: of `line_before` only the rectangle.
pub fn geometry_line(frame: &SuggestionFrame, drawn: &Drawn) -> serde_json::Value {
    let r = |r: Option<Rect>| r.map(|r| [r.x, r.y, r.w, r.h]);
    serde_json::json!({
        "event": "hint_geometry",
        "renderer": drawn.renderer,
        "backdrop_available": drawn.backdrop_available,
        "app": frame.origin.app,
        "class": frame.origin.class_name,
        "level": frame.origin.level,
        "caret": r(frame.caret),
        "line": r(frame.line),
        "line_before": r(frame.line_before.as_ref().map(|(rect, _)| *rect)),
        "line_step": frame.line_step,
        "element": r(frame.field),
        "dpi": frame.dpi,
        "font": frame.font.as_ref().map(|f| serde_json::json!({"name": f.name, "points": f.points})),
        "placement": format!("{:?}", frame.placement),
        "drawn": drawn.mode,
        "window": r(drawn.window),
        "panel": r(drawn.panel),
        "input_safe": drawn.input_safe,
        "baseline_y": drawn.baseline_y,
        "font_guessed": frame.font_guessed,
        "guessed_family": drawn.guessed_family,
        "guess_width_error": drawn.guess_error,
        "ink": drawn.ink.map(|(rgb, a, source)| serde_json::json!({"rgb": rgb, "alpha": a, "source": source})),
        "pixel_fit": drawn.fit.as_ref().map(|o| serde_json::json!({
            "applied": o.applied,
            "reliable": o.reliable,
            "cached": o.cached,
            "ms": o.ms,
            "to_panel": o.to_panel,
            "skipped": o.skipped,
            "background": o.background,
            "font_size_px": o.font_size_px,
            "font_width_scale": o.font_width_scale,
            "fit": o.fit.map(|f| serde_json::json!({"shift": f.shift, "r2": f.r2, "rmse": f.rmse, "margin": f.margin})),
        })),
    })
}

#[cfg(windows)]
pub use win::OverlayView;

/// Turns of the field icon's place: each show or hide starts a turn, and a place chosen in the
/// spot thread for an older turn is dropped. A show at another field (`K` tells fields apart) hides the icon standing
/// now at once, so it does not stay at the previous window's field while the new place is chosen;
/// the same field moved or grown keeps it until then, without a flicker.
#[derive(Debug)]
#[cfg_attr(not(windows), allow(dead_code))] // the window lives on Windows; the turns are tested everywhere
pub(crate) struct IconTurns<K> {
    turn: u64,
    field: Option<K>,
}

impl<K> Default for IconTurns<K> {
    fn default() -> Self {
        IconTurns { turn: 0, field: None }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
impl<K: PartialEq> IconTurns<K> {
    /// A show at `field`: its turn, and whether the icon standing now goes at once (it stands at another field).
    pub(crate) fn show(&mut self, field: K) -> (u64, bool) {
        self.turn += 1;
        let other = self.field.as_ref().is_some_and(|f| *f != field);
        self.field = Some(field);
        (self.turn, other)
    }

    pub(crate) fn hide(&mut self) {
        self.turn += 1;
        self.field = None;
    }

    /// A place chosen for `turn` is still wanted: no show or hide came after it.
    pub(crate) fn current(&self, turn: u64) -> bool {
        self.turn == turn
    }
}

/// The families the hint can be drawn in, for the per-app font choice; empty off Windows.
pub fn font_families() -> Vec<String> {
    #[cfg(windows)]
    {
        overlay::font_families()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[cfg(windows)]
mod win {
    use super::{HintPlacementProof, IconTurns, PlannedWrap, field_font, retain_wrap_after_input, same_row_continuation, to_list_request, to_request};
    use crate::{Font, IconClick, ListFrame, Rect, SuggestionFrame, SuggestionView, Target, Presentation, PresentationKind, PresentationStatus};
    use overlay::{Overlay, Renderer, StartError, TextMeasure};
    use std::sync::{Arc, Mutex};

    /// What the suggestion window shows: the suggestion or the fix of a typo, drawn the same way in one window.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Shown {
        Suggestion,
        Fix,
    }

    /// What tells the icon's fields apart: the window, its focus, the process and the element's runtime id.
    type IconField = (isize, isize, u32, Vec<i32>);

    /// The overlay window and a DirectWrite measurer, both living in the loop's thread.
    pub struct OverlayView {
        overlay: Overlay,
        measure: TextMeasure,
        /// What the suggestion window shows: hiding one kind leaves the other kind, shown after it, in place.
        shown: Option<Shown>,
        /// The command count before the last show or hide ([`overlay::Overlay::wait_frame`]).
        hint_presentation: Option<Presentation>,
        hint_placement: HintPlacementProof,
        list_presentation: Option<Presentation>,
        /// Counts the icon's shows and hides: a place chosen for an older show is dropped. Under its lock the chosen
        /// place is sent and the hide is sent, so the two reach the overlay in the order they were decided.
        icon_turn: Arc<Mutex<IconTurns<IconField>>>,
        wrap_plan: Option<PlannedWrap>,
    }

    impl OverlayView {
        /// DirectComposition first; the window falls back to the layered window by itself.
        pub fn start() -> Result<OverlayView, String> {
            let overlay = Overlay::start(Renderer::DComp).map_err(|e: StartError| e.to_string())?;
            let measure = TextMeasure::new()?;
            Ok(OverlayView { overlay, measure, shown: None, hint_presentation: None, hint_placement: HintPlacementProof::default(), list_presentation: None, icon_turn: Arc::new(Mutex::new(IconTurns::default())), wrap_plan: None })
        }

        /// The window itself: the diagnostics `status()`.
        pub fn overlay(&self) -> &Overlay {
            &self.overlay
        }

        /// Diagnostics for the exact acknowledged hint; never waits on the render thread.
        /// The duration argument remains for callers of the previous blocking API.
        pub fn drawn(&self, _timeout: std::time::Duration) -> super::Drawn {
            match self.hint_presentation.as_ref() {
                Some(receipt) if receipt.status() == PresentationStatus::Visible => {
                    let f = self.overlay.frame();
                    if f.hint_presentation != Some((receipt.generation, receipt.kind)) { return super::Drawn::default(); }
                    let status = self.overlay.status();
                    super::Drawn {
                    renderer: Some(status.renderer.name()),
                    backdrop_available: Some(status.renderer == overlay::Renderer::DComp && status.backdrop_unavailable.is_none()),
                    mode: Some(match (f.kind, f.wrapped) {
                        (Some(crate::Placement::Mirror), _) => "panel",
                        (_, true) => "wrapped",
                        _ => "line",
                    }),
                    window: f.window,
                    panel: f.panel,
                    baseline_y: Some(f.baseline_y),
                    guessed_family: f.guess.as_ref().map(|g| g.0.clone()),
                    guess_error: f.guess.as_ref().and_then(|g| g.1),
                    fit: f.fit.clone(),
                    ink: f.ink.map(|(c, s)| (c.rgb_bytes(), c.a, s)),
                    input_safe: Some(f.input_safe),
                    }
                },
                _ => super::Drawn::default(),
            }
        }
    }

    impl SuggestionView for OverlayView {
        fn hint_is_inline(&self) -> bool {
            let frame = self.overlay.frame();
            self.hint_placement.keeps_on_input(frame.hint_presentation, frame.input_safe, frame.visible)
        }
        fn prepare_hint_input(&mut self) -> bool {
            let safe = self.hint_is_inline();
            match self.hint_presentation.as_ref().filter(|receipt| receipt.status() != PresentationStatus::Visible) {
                Some(receipt) => match receipt.retire_hint_for_input() {
                    overlay::HintPaint::None => safe,
                    overlay::HintPaint::Inline => true,
                    overlay::HintPaint::Unsafe => false,
                },
                None => self.hint_is_inline(),
            }
        }
        fn input_clearer(&self) -> Option<crate::InputClearer> {
            let handle = self.overlay.input_clear_handle();
            Some(Arc::new(move || handle.clear_for_input()))
        }
        fn panel_input_clearer(&self) -> Option<crate::PanelInputClearer> {
            let handle = self.overlay.input_clear_handle();
            Some(Arc::new(move |generation| handle.request_panel_for_input(generation)))
        }
        fn clear_for_input(&mut self) -> Option<overlay::InputClearance> {
            let clearance = self.overlay.clear_for_input();
            self.wrap_plan = retain_wrap_after_input(self.wrap_plan.take());
            self.hint_presentation = None;
            self.hint_placement.clear();
            self.list_presentation = None;
            self.shown = None;
            Some(clearance)
        }
        fn prepare_wrap(&mut self, frame: &SuggestionFrame) -> crate::PreviewPreparation {
            if let Some(job) = &self.wrap_plan
                && matches!(job.result, Some(crate::PreviewPreparation::Ready { .. }))
                && same_row_continuation(&job.frame, frame)
                && let (Some(metrics), Some(field), Some(caret)) = (&job.metrics, frame.field, frame.caret)
                && metrics.font_width_scale.is_finite() && metrics.font_width_scale > 0.0
                && let Ok(width) = self.measure.width_px(&metrics.font, frame.dpi, &frame.text)
                && width.is_finite() && width >= 0.0
                && f64::from(caret.x) + f64::from(caret.w) + f64::from(width) * f64::from(metrics.font_width_scale)
                    <= f64::from(field.x) + f64::from(field.w)
            {
                // The actual previous face proves this remaining text fits the
                // current row. No native space mutation is needed, so there is
                // no reason to hide it while another async plan is pending.
                return crate::PreviewPreparation::Ready { additional_lines: 0 };
            }
            if let Some(job) = &self.wrap_plan {
                if job.frame == *frame && (job.result == Some(crate::PreviewPreparation::Unavailable)
                    || job.started.elapsed() < std::time::Duration::from_secs(2)) {
                    return job.result.unwrap_or(crate::PreviewPreparation::Pending);
                }
            }
            let Some(request) = to_request(frame) else { return crate::PreviewPreparation::Unavailable; };
            self.wrap_plan = Some(PlannedWrap { frame: frame.clone(), started: std::time::Instant::now(),
                reply: self.overlay.plan_wrap(request), result: None, metrics: None });
            crate::PreviewPreparation::Pending
        }
        fn poll_wrap(&mut self) -> bool {
            let Some(job) = self.wrap_plan.as_mut().filter(|job| job.result.is_none()) else { return false; };
            let result = match job.reply.try_recv() {
                Ok(Ok(plan)) if plan.lines > 0 && plan.lines <= u8::MAX as u32 + 1
                    && plan.font_size_px.is_finite() && plan.font_size_px > 0.0 => {
                    let ready = crate::PreviewPreparation::Ready { additional_lines: (plan.lines - 1) as u8 };
                    job.metrics = Some(plan);
                    ready
                }
                Err(std::sync::mpsc::TryRecvError::Empty) if job.started.elapsed() < std::time::Duration::from_secs(2) => return false,
                _ => crate::PreviewPreparation::Unavailable,
            };
            job.result = Some(result);
            true
        }
        fn presentation(&self, kind: PresentationKind) -> Option<Presentation> {
            let receipt = if kind == PresentationKind::List { &self.list_presentation } else { &self.hint_presentation };
            receipt.as_ref().filter(|r| r.kind == kind).cloned()
        }

        fn hide_from_capture(&mut self, hidden: bool) {
            self.overlay.hide_from_capture(hidden);
        }

        fn text_width(&mut self, text: &str, font: &Font, dpi: u32) -> Option<i32> {
            let font = field_font(font)?;
            self.measure.width_px(&font, dpi, text).ok().map(|w| w.ceil() as i32)
        }

        fn show(&mut self, frame: &SuggestionFrame) {
            self.put(frame, Shown::Suggestion, false);
        }

        fn show_continuation(&mut self, frame: &SuggestionFrame) {
            // Only over the suggestion this view still shows; after any hide or a fix it is an ordinary show.
            let continuing = self.shown == Some(Shown::Suggestion) && self.hint_presentation.is_some();
            self.put(frame, Shown::Suggestion, continuing);
        }

        fn hide(&mut self) {
            self.take(Shown::Suggestion);
        }

        fn hide_at_once(&mut self) {
            // `take` relinquishes `shown` when a normal fade starts, before its
            // pixels disappear. Force-clear that fading pane as well.
            self.overlay.hide_at_once();
            // Runtime also uses this to conceal a frame while its new plan is
            // pending. Retire completed font evidence, but keep that reply.
            if self.wrap_plan.as_ref().is_some_and(|job| job.result.is_some()) {
                self.wrap_plan = None;
            }
            self.hint_presentation = None;
            self.hint_placement.clear();
            self.shown = None;
        }

        /// The fix is a completion like any other («suggesting the fix inline the same way they suggest
        /// any other completion»): `frame.text` is drawn where a suggestion would be. `typed` is what `Tab` replaces;
        /// the window does not draw it.
        fn show_fix(&mut self, frame: &SuggestionFrame, _typed: &str) {
            self.put(frame, Shown::Fix, false);
        }

        fn hide_fix(&mut self) {
            self.take(Shown::Fix);
        }

        fn show_list(&mut self, frame: &ListFrame) {
            match to_list_request(frame) {
                Some(request) => {
                    self.list_presentation = Some(self.overlay.show_list_tracked(request));
                }
                None => {
                    self.overlay.hide_list();
                }
            }
        }

        fn hide_list(&mut self) {
            self.list_presentation = None;
            self.overlay.hide_list();
        }

        /// The place is chosen in its own thread: asking the application what lies at the place
        /// takes up to 250 ms, too long for the loop that shows suggestions; the icon appears once chosen.
        fn show_icon(&mut self, field: Rect, dpi: u32, target: &Target) {
            let (turn, other) = {
                let mut turns = self.icon_turn.lock().unwrap_or_else(|e| e.into_inner());
                turns.show((target.foreground, target.focus, target.pid, target.element_id.clone()))
            };
            if other {
                self.overlay.hide_icon();
            }
            let hwnd = if target.focus != 0 { target.focus } else { target.foreground };
            let spots = overlay::icon_spots(field, hwnd, dpi);
            let (icon, icon_turn, target) = (self.overlay.icon_handle(), self.icon_turn.clone(), target.clone());
            let spawned = std::thread::Builder::new().name("writepilot-icon-spot".into()).spawn(move || {
                // the place counts when the icon and its gap around are free, not the icon's square alone
                let spot = overlay::geometry::first_free_spot(&spots, |r| {
                    let r = overlay::geometry::icon_clearance(r, dpi, &overlay::LOOK);
                    writepilot_field::spot_is_free(
                        writepilot_field::Rect { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h },
                        &target,
                    )
                });
                let turns = icon_turn.lock().unwrap_or_else(|e| e.into_inner());
                if turns.current(turn) {
                    match spot {
                        Some(spot) => icon.show_icon_at(spot, dpi),
                        // every place taken: no icon at this field, not even where it stood before
                        None => icon.hide_icon(),
                    };
                }
            });
            if spawned.is_err() {
                // no thread for the check: no place is known to be free
                self.overlay.hide_icon();
            }
        }

        fn hide_icon(&mut self) {
            self.icon_turn.lock().unwrap_or_else(|e| e.into_inner()).hide();
            self.overlay.hide_icon();
        }

        fn list_clicks(&mut self) -> Vec<(u64, usize)> {
            self.overlay.list_clicks()
        }

        fn strip_moves(&mut self) -> Vec<(i32, i32)> {
            self.overlay.strip_moves()
        }
        fn icon_clicks(&mut self) -> Vec<IconClick> {
            self.overlay.icon_events().try_iter().collect()
        }

        fn alt_held(&self) -> bool {
            overlay::alt_held()
        }
    }

    impl OverlayView {
        fn put(&mut self, frame: &SuggestionFrame, kind: Shown, continuation: bool) {
            match to_request(frame) {
                Some(request) => {
                    let presentation_kind = if kind == Shown::Suggestion { PresentationKind::Hint } else { PresentationKind::Fix };
                    self.hint_presentation = Some(if continuation {
                        self.overlay.show_tracked_continuation(request, presentation_kind)
                    } else {
                        self.overlay.show_tracked(request, presentation_kind)
                    });
                    if kind == Shown::Suggestion {
                        self.hint_placement.track(self.hint_presentation.as_ref().unwrap().generation, frame);
                    } else { self.hint_placement.clear(); }
                    self.shown = Some(kind);
                }
                None => {
                    self.overlay.hide();
                    self.hint_presentation = None;
                    self.hint_placement.clear();
                    self.shown = None;
                }
            }
        }

        fn take(&mut self, kind: Shown) {
            if self.shown.is_none_or(|shown| shown == kind) {
                self.overlay.hide();
                self.wrap_plan = None;
                self.hint_presentation = None;
                self.hint_placement.clear();
                self.shown = None;
            }
        }
    }

    #[cfg(test)]
    mod continuation_tests {
        use super::*;

        fn planned(frame: SuggestionFrame) -> PlannedWrap {
            let (_tx, reply) = std::sync::mpsc::channel();
            PlannedWrap {
                frame, started: std::time::Instant::now(), reply,
                result: Some(crate::PreviewPreparation::Ready { additional_lines: 0 }),
                metrics: Some(overlay::WrapPlan {
                    lines: 1, font_size_px: 33.0,
                    font: overlay::FieldFont { family: "Segoe UI".into(), size_pt: 11.0,
                        weight: 400, italic: false, color: None, guessed: false }, font_width_scale: 1.0,
                }),
            }
        }

        #[test]
        fn continuing_prefix_that_fits_the_row_does_not_wait_for_another_wrap_plan() {
            let mut view = OverlayView::start().unwrap();
            let mut before = super::super::tests::frame();
            before.text = " reply".into();
            before.caret = Some(Rect { x: 400, y: 300, w: 1, h: 44 });
            before.field = Some(Rect { x: 100, y: 290, w: 900, h: 64 });
            before.line_before = Some((Rect { x: 100, y: 300, w: 300, h: 44 }, "Thanks for the quick".into()));
            view.wrap_plan = Some(planned(before.clone()));
            let mut after = before.clone();
            after.text = "reply".into();
            after.caret.as_mut().unwrap().x += 8;
            let (rect, prefix) = after.line_before.as_mut().unwrap();
            rect.w += 8;
            prefix.push(' ');
            assert_eq!(view.prepare_wrap(&after), crate::PreviewPreparation::Ready { additional_lines: 0 },
                "a consumed prefix must not hide a fitting hint while an identical font is planned asynchronously");

            for changed in 0..8 {
                view.wrap_plan = Some(planned(before.clone()));
                let mut different = after.clone();
                match changed {
                    0 => different.origin.element += 1,
                    1 => different.caret.as_mut().unwrap().y += 45,
                    2 => different.font.as_mut().unwrap().points = Some(12.0),
                    3 => different.dpi = 192,
                    4 => different.field.as_mut().unwrap().w = 320,
                    5 => different.text = "an unrelated suggestion".into(),
                    6 => different.text.push_str(&" too much text".repeat(30)),
                    _ => different.caret.as_mut().unwrap().x = 990,
                }
                assert_eq!(view.prepare_wrap(&different), crate::PreviewPreparation::Pending,
                    "changed scope or overflowing text must get a fresh plan, case {changed}");
            }
            view.wrap_plan = Some(planned(before));
            view.hide_at_once();
            assert_eq!(view.prepare_wrap(&after), crate::PreviewPreparation::Pending,
                "forced hiding invalidates a ready font plan before the source can return");
            view.hide_at_once();
            let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while !view.poll_wrap() && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!(view.prepare_wrap(&after), crate::PreviewPreparation::Ready { additional_lines: 0 },
                "concealing a pending frame must preserve and complete its new plan");
        }

        #[test]
        fn acceptance_pixel_clear_keeps_only_a_ready_plan_for_a_fresh_same_row_suffix() {
            let mut view = OverlayView::start().unwrap();
            let mut before = super::super::tests::frame();
            before.text = " reply, see you".into();
            before.caret = Some(Rect { x: 400, y: 300, w: 1, h: 44 });
            before.field = Some(Rect { x: 100, y: 290, w: 900, h: 64 });
            before.line_before = Some((Rect { x: 100, y: 300, w: 300, h: 44 }, "Thanks for the quick".into()));
            view.wrap_plan = Some(planned(before.clone()));
            view.clear_for_input();
            assert!(view.presentation(PresentationKind::Hint).is_none(), "font evidence is no visible hint receipt");
            let mut after = before;
            after.text = " see you".into();
            after.caret.as_mut().unwrap().x += 78;
            after.line_before.as_mut().unwrap().0.w += 78;
            after.line_before.as_mut().unwrap().1.push_str(" reply,");
            assert_eq!(view.prepare_wrap(&after), crate::PreviewPreparation::Ready { additional_lines: 0 },
                "fresh accepted source may reuse its already measured fitting face after pixel clearance");
            after.origin.window.0 += 1;
            assert_eq!(view.prepare_wrap(&after), crate::PreviewPreparation::Pending, "a foreign source must plan again");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Placement, Rect};

    /// A place chosen for an older show is dropped, and a show at another
    /// field hides the icon at once while the same field moved keeps it.
    #[test]
    fn icon_places_of_older_turns_are_dropped_and_another_field_hides_at_once() {
        let mut t = IconTurns::default();
        assert_eq!(t.show("a"), (1, false), "the first show has nothing to hide");
        assert_eq!(t.show("a"), (2, false), "the same field moved keeps its icon until the new place");
        assert!(!t.current(1), "the place chosen for the first show comes too late");
        assert!(t.current(2));
        assert_eq!(t.show("b"), (3, true), "another field: the icon goes at once");
        assert!(!t.current(2));
        t.hide();
        assert!(!t.current(3), "a hide drops the place still being chosen");
        assert_eq!(t.show("b"), (5, false), "after a hide nothing stands to hide");
    }
    use overlay::Rgba;
    use writepilot_core::suggest::{Anchor, List, ListItem};

    pub(super) fn frame() -> SuggestionFrame {
        SuggestionFrame {
            text: "ld, how are you".into(),
            placement: Placement::Inline,
            caret: Some(Rect { x: 412, y: 300, w: 2, h: 44 }),
            field: Some(Rect { x: 100, y: 290, w: 900, h: 64 }),
            dpi: 216,
            font: Some(Font { name: Some("Segoe UI".into()), points: Some(11.0), color: Some(0x0000_00FF) }),
            line: Some(Rect { x: 110, y: 300, w: 304, h: 44 }),
            line_before: Some((Rect { x: 110, y: 300, w: 302, h: 44 }, "Hello wor".into())),
            line_step: Some(50),
            origin: crate::FrameOrigin { app: "notepad.exe".into(), class_name: "RichEditD2DPT".into(), element: 7, window: (101, 102, 103), level: "Uia".into() },
            font_guessed: false,
            pixel_fit: None,
            free_lines_below: None,
        }
    }

    fn completed_plan() -> PlannedWrap {
        let (_tx, reply) = std::sync::mpsc::channel();
        PlannedWrap { frame: frame(), started: std::time::Instant::now(), reply,
            result: Some(crate::PreviewPreparation::Ready { additional_lines: 0 }),
            metrics: Some(overlay::WrapPlan { lines: 1, font_size_px: 33.0,
                font: field_font(frame().font.as_ref().unwrap()).unwrap(), font_width_scale: 1.0 }) }
    }

    #[test]
    fn pixel_clear_keeps_ready_font_evidence_without_granting_a_presentation() {
        let plan = completed_plan(); let source = plan.frame.clone();
        let kept = retain_wrap_after_input(Some(plan));
        assert!(kept.is_some(), "clearing pixels must not discard an already measured face needed by a confirmed same-row suffix");
        let kept = kept.unwrap();
        assert_eq!(kept.frame, source);
        assert_eq!(kept.metrics.unwrap().font_size_px, 33.0);
        // No receipt is manufactured: the current reading and a new tracked
        // render still own visibility and acceptance of that suffix.
    }

    #[test]
    fn pixel_clear_drops_pending_failed_and_incomplete_plan_evidence() {
        for result in [None, Some(crate::PreviewPreparation::Pending), Some(crate::PreviewPreparation::Unavailable)] {
            let mut plan = completed_plan(); plan.result = result;
            assert!(retain_wrap_after_input(Some(plan)).is_none());
        }
        let mut plan = completed_plan(); plan.metrics = None;
        assert!(retain_wrap_after_input(Some(plan)).is_none());
    }

    #[test]
    fn pending_matching_prefix_frame_keeps_older_inline_placement_without_acceptance() {
        let mut proof = HintPlacementProof::default();
        let first = frame();
        proof.track(11, &first);
        assert!(proof.inline(Some((11, crate::PresentationKind::Hint)), Some(Placement::Inline), true));
        let mut next = first.clone();
        next.text = "d, how are you".into();
        next.caret.as_mut().unwrap().x += 8;
        next.line_before.as_mut().unwrap().1.push('l');
        proof.track(12, &next);
        assert!(proof.inline(Some((11, crate::PresentationKind::Hint)), Some(Placement::Inline), true),
            "A stays valid only because input separately retires pending B before its physical commit");
        let pending = crate::Presentation::pending(13, crate::PresentationKind::Hint);
        next.text.push_str(" tomorrow");
        proof.track(pending.generation, &next);
        assert!(proof.inline(Some((11, crate::PresentationKind::Hint)), Some(Placement::Inline), true));
        assert_eq!(pending.status(), crate::PresentationStatus::Pending,
            "retaining safe A pixels never acknowledges the latest command B for acceptance");
    }

    #[test]
    fn a_panel_reported_input_safe_keeps_its_pixels_only_within_its_own_lineage() {
        let observed = Some((11, crate::PresentationKind::Hint));
        let first = frame();
        let mut proof = HintPlacementProof::default();
        proof.track(11, &first);
        assert!(proof.keeps_on_input(observed, true, true), "a panel clear of the field stays");
        assert!(!proof.keeps_on_input(observed, false, true), "a panel that may cover typed text does not");
        assert!(!proof.keeps_on_input(observed, true, false));
        let mut other = first.clone(); other.origin.element += 1;
        proof.track(12, &other);
        assert!(!proof.keeps_on_input(observed, true, true), "another field's panel is not vouched for");
    }

    #[test]
    fn inline_placement_history_never_trusts_panels_hidden_surfaces_or_another_source() {
        let observed = Some((11, crate::PresentationKind::Hint));
        let first = frame();
        let mut proof = HintPlacementProof::default();
        proof.track(11, &first);
        assert!(!proof.inline(observed, Some(Placement::Mirror), true), "actual panel beats requested Inline");
        assert!(!proof.inline(observed, Some(Placement::Inline), false), "hidden old frame is not visible proof");
        assert!(!proof.inline(Some((11, crate::PresentationKind::Fix)), Some(Placement::Inline), true));
        assert!(!proof.inline(None, Some(Placement::Inline), true));
        assert!(!proof.inline(Some((10, crate::PresentationKind::Hint)), Some(Placement::Inline), true));
        let mut other = first.clone(); other.origin.element += 1;
        proof.track(12, &other);
        assert!(!proof.inline(observed, Some(Placement::Inline), true), "another field cannot adopt A's old pixels");
        assert!(proof.inline(Some((12, crate::PresentationKind::Hint)), Some(Placement::Inline), true));
        proof.clear();
        assert!(!proof.inline(Some((12, crate::PresentationKind::Hint)), Some(Placement::Inline), true), "clear retires source evidence");
        proof.track(14, &first);
        assert!(!proof.inline(observed, Some(Placement::Inline), true), "a new field with identical metadata cannot adopt a picture from before the clear");
        let mut unsafe_next = first.clone(); unsafe_next.placement = Placement::Mirror;
        proof.track(11, &first); proof.track(12, &unsafe_next);
        assert!(!proof.inline(observed, Some(Placement::Inline), true), "a potentially unsafe new panel requires clearing even before it draws");
    }

    #[test]
    fn pending_frame_retires_inline_history_when_geometry_font_or_continuation_changes() {
        let first = frame();
        let mut cases = Vec::new();
        let mut f = first.clone(); f.caret.as_mut().unwrap().y += 20; cases.push(f);
        let mut f = first.clone(); f.dpi += 24; cases.push(f);
        let mut f = first.clone(); f.font.as_mut().unwrap().points = Some(14.0); cases.push(f);
        let mut f = first.clone(); f.field.as_mut().unwrap().w -= 20; cases.push(f);
        let mut f = first.clone(); f.text = "different answer".into(); cases.push(f);
        let mut f = first.clone(); f.caret.as_mut().unwrap().x += 8; f.line_before.as_mut().unwrap().1.push('x'); cases.push(f);
        for next in cases {
            let mut proof = HintPlacementProof::default(); proof.track(11, &first); proof.track(12, &next);
            assert!(!proof.inline(Some((11, crate::PresentationKind::Hint)), Some(Placement::Inline), true),
                "an incompatible pending frame retires the previous source's placement proof");
        }
    }

    #[test]
    fn a_guessed_font_goes_to_the_window_as_a_guess_without_a_size() {
        let mut f = frame();
        f.font = Some(Font { name: Some("Open Sans".into()), points: None, color: None });
        f.font_guessed = true;
        let font = to_request(&f).unwrap().font.unwrap();
        assert_eq!((font.family.as_str(), font.guessed), ("Open Sans", true));
        f.font_guessed = false;
        assert_eq!(to_request(&f).unwrap().font, None, "a reported font without a size is not drawn in the line");
    }

    #[test]
    fn geometry_line_has_the_rectangles_and_no_text_of_the_field() {
        let f = frame();
        let drawn = Drawn {
            mode: Some("line"),
            window: Some(Rect { x: 412, y: 296, w: 160, h: 52 }),
            baseline_y: Some(336),
            guessed_family: Some("Open Sans".into()),
            guess_error: Some(0.012),
            fit: Some(overlay::pixel::Outcome { applied: 3, reliable: true, ms: 4.5, ..Default::default() }),
            input_safe: Some(true),
            ..Drawn::default()
        };
        let line = geometry_line(&f, &drawn);
        assert_eq!(line["input_safe"], true);
        assert_eq!((line["pixel_fit"]["applied"].as_i64(), line["pixel_fit"]["reliable"].as_bool()), (Some(3), Some(true)));
        let text = line.to_string();
        assert!(!text.contains("Hello wor") && !text.contains("how are you"), "{text}");
        assert_eq!(line["app"], "notepad.exe");
        assert_eq!(line["class"], "RichEditD2DPT");
        assert_eq!(line["caret"], serde_json::json!([412, 300, 2, 44]));
        assert_eq!(line["line_before"], serde_json::json!([110, 300, 302, 44]));
        assert_eq!(line["line_step"], 50);
        assert_eq!(line["element"], serde_json::json!([100, 290, 900, 64]));
        assert_eq!(line["font"], serde_json::json!({"name": "Segoe UI", "points": 11.0}));
        assert_eq!(line["drawn"], "line");
        assert_eq!(line["window"], serde_json::json!([412, 296, 160, 52]));
        assert_eq!(line["baseline_y"], 336);
        assert_eq!(line["guessed_family"], "Open Sans");
        assert!((line["guess_width_error"].as_f64().unwrap() - 0.012).abs() < 1e-6);
    }

    #[test]
    fn frame_becomes_the_same_request() {
        let r = to_request(&frame()).unwrap();
        assert_eq!(r.text, "ld, how are you");
        assert_eq!(r.placement, Placement::Inline);
        assert_eq!(r.caret, Some(Rect { x: 412, y: 300, w: 2, h: 44 }));
        assert_eq!(r.field, Rect { x: 100, y: 290, w: 900, h: 64 });
        assert_eq!(r.dpi, 216);
        assert_eq!(r.line, Some(Rect { x: 110, y: 300, w: 304, h: 44 }));
        assert_eq!(r.line_before, Some((Rect { x: 110, y: 300, w: 302, h: 44 }, "Hello wor".to_owned())));
        assert_eq!(r.line_step, Some(50));
        let f = r.font.unwrap();
        assert_eq!((f.family.as_str(), f.size_pt, f.weight, f.italic), ("Segoe UI", 11.0, 400, false));
        // COLORREF 0x00BBGGRR: 0xFF is pure red.
        assert_eq!(f.color, Some(Rgba::rgb(255, 0, 0)));
    }

    #[test]
    fn overlay_calibration_identity_includes_the_window_and_editor() {
        let original = frame();
        let id = to_request(&original).unwrap().field_id;
        assert_ne!(id, 0);
        let mut reflowed = original.clone();
        reflowed.field.as_mut().unwrap().w += 100;
        assert_eq!(to_request(&reflowed).unwrap().field_id, id);
        for window in [(201, 102, 103), (101, 202, 103), (101, 102, 203)] {
            let mut changed = original.clone();
            changed.origin.window = window;
            assert_ne!(to_request(&changed).unwrap().field_id, id);
        }
        let mut changed = original;
        changed.origin.element += 1;
        assert_ne!(to_request(&changed).unwrap().field_id, id);
        changed.origin.window.0 = 0;
        assert_eq!(to_request(&changed).unwrap().field_id, 0);
    }

    #[test]
    fn half_known_font_is_no_font() {
        let mut f = frame();
        f.font = Some(Font { name: Some("Segoe UI".into()), points: None, color: None });
        assert_eq!(to_request(&f).unwrap().font, None);
        f.font = Some(Font { name: Some(String::new()), points: Some(11.0), color: None });
        assert_eq!(to_request(&f).unwrap().font, None);
    }

    #[test]
    fn caret_stands_in_for_a_missing_field_and_nothing_known_shows_nothing() {
        let mut f = frame();
        f.field = None;
        assert_eq!(to_request(&f).unwrap().field, Rect { x: 412, y: 300, w: 2, h: 44 });
        f.caret = None;
        assert_eq!(to_request(&f), None);
    }

    fn list(kind: ListKind, numbered: bool, items: &[(&str, &str)], selected: Option<usize>, anchor: Anchor) -> ListFrame {
        ListFrame {
            list: List {
                kind,
                items: items.iter().map(|(t, l)| ListItem { text: (*t).into(), label: (*l).into(), mark: false, emoji: false }).collect(),
                numbered,
                selected,
                anchor,
                ticket: 7,
            },
            caret: Some(Rect { x: 412, y: 300, w: 2, h: 44 }),
            field: Some(Rect { x: 100, y: 290, w: 900, h: 64 }),
            dpi: 144,
            strip_at: None,
        }
    }

    #[test]
    fn numbered_list_leads_with_the_number_and_hangs_under_the_caret() {
        let f = list(ListKind::Synonyms, true, &[("there", "1"), ("then", "2"), ("the", "3")], None, Anchor::Caret);
        let r = to_list_request(&f).unwrap();
        assert_eq!(
            r.rows,
            vec![
                ListRow { lead: "1".into(), main: "there".into(), mark: false, emoji: false },
                ListRow { lead: "2".into(), main: "then".into(), mark: false, emoji: false },
                ListRow { lead: "3".into(), main: "the".into(), mark: false, emoji: false },
            ]
        );
        assert_eq!((r.selected, r.emoji, r.strip, r.anchor, r.dpi), (None, false, false, Rect { x: 412, y: 300, w: 2, h: 44 }, 144));
    }

    /// The strip's places side by side, the place number small in front, the mark of place 0 and the
    /// emoji of place 4 flagged; without numbers no lead at all.
    #[test]
    fn strip_rows_carry_the_place_number_the_mark_and_the_emoji() {
        let mut f = list(ListKind::Strip, true, &[("", "1"), ("встреча", "2"), ("\u{1F91D}", "3")], Some(1), Anchor::Caret);
        f.list.items[0].mark = true;
        f.list.items[2].emoji = true;
        let r = to_list_request(&f).unwrap();
        assert_eq!(r.rows, vec![
            ListRow { lead: "1".into(), main: "".into(), mark: true, emoji: false },
            ListRow { lead: "2".into(), main: "встреча".into(), mark: false, emoji: false },
            ListRow { lead: "3".into(), main: "\u{1F91D}".into(), mark: false, emoji: true },
        ]);
        assert_eq!((r.strip, r.emoji, r.selected, r.at), (true, false, Some(1), None));
        // the strip where the user dragged it; a list never
        f.strip_at = Some((40, 900));
        assert_eq!(to_list_request(&f).unwrap().at, Some((40, 900)));
        f.list.kind = ListKind::Synonyms;
        assert_eq!(to_list_request(&f).unwrap().at, None);
        f.list.kind = ListKind::Strip;
        f.list.numbered = false;
        assert!(to_list_request(&f).unwrap().rows.iter().all(|row| row.lead.is_empty()));
    }

    #[test]
    fn emoji_list_leads_with_the_emoji_and_keeps_the_marked_item() {
        let f = list(ListKind::Emoji, false, &[("\u{1F602}", ":joy:"), ("\u{1F639}", ":joy_cat:")], Some(0), Anchor::Caret);
        let r = to_list_request(&f).unwrap();
        assert_eq!(r.rows[0], ListRow { lead: "\u{1F602}".into(), main: ":joy:".into(), mark: false, emoji: false });
        assert_eq!(r.rows[1], ListRow { lead: "\u{1F639}".into(), main: ":joy_cat:".into(), mark: false, emoji: false });
        assert_eq!((r.selected, r.emoji), (Some(0), true));
    }

    #[test]
    fn selection_list_hangs_under_the_given_rectangle_or_the_field_and_nothing_shows_nothing() {
        let mut f = list(ListKind::Synonyms, true, &[("quick", "1")], Some(5), Anchor::Selection);
        f.caret = Some(Rect { x: 300, y: 310, w: 96, h: 30 });
        let r = to_list_request(&f).unwrap();
        assert_eq!(r.anchor, Rect { x: 300, y: 310, w: 96, h: 30 });
        // a marked item outside the list marks nothing
        assert_eq!(r.selected, None);
        f.caret = None;
        assert_eq!(to_list_request(&f).unwrap().anchor, Rect { x: 100, y: 290, w: 900, h: 64 });
        f.field = None;
        assert_eq!(to_list_request(&f), None);
        let mut empty = list(ListKind::Emoji, false, &[], None, Anchor::Caret);
        assert_eq!(to_list_request(&empty), None);
        empty.caret = None;
        assert_eq!(to_list_request(&empty), None);
    }
}
