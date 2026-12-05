//! WritePilot suggestion display: the grey hint in the line
//! right after the caret, the compact mirror panel above the field, the list window under the caret or the selection
//! (emoji, Word Alternatives, Synonyms), the small icon next to the active field.
//!
//! # Interface for the system layer
//!
//! The overlay reads nothing from foreign fields. The system layer reads the field and passes, in
//! physical screen pixels:
//!
//! - the caret rectangle ([`Request::caret`], `None` if no source gave a trustworthy one),
//! - the field rectangle ([`Request::field`]) and the DPI of the monitor the caret is on ([`Request::dpi`]),
//! - the field's font ([`FieldFont`]: family, size in points, weight, italic, text colour) if it is known,
//! - the suggestion text and the [`Placement`] from [`writepilot_core::suggest::placement`],
//! - when the field gives them, the caret's visual line, the text before the caret on it and the line step
//!   ([`Request::line`], [`Request::line_before`], [`Request::line_step`]).
//!
//! The caller decides the placement (`writepilot_core::suggest::placement`); the overlay only draws what it is told:
//! a request for the hint in the line without a font is drawn in the mirror panel, a hint longer than the rest of
//! the line wraps in the same window. [`TextMeasure::width_px`] measures text in the field's font
//! for callers that need it.
//!
//! On Windows, [`Overlay`] owns one thread with its own message loop, the hint window and the icon window. Every
//! call posts a command and returns at once; the caller never waits for drawing ([`Overlay::wait_frame`] exists for
//! checks). Icon clicks arrive on [`Overlay::icon_events`]. [`Overlay::status`] is the state for Diagnostics:
//! drawing method, device losses and recreations, time of the last frame.
//!
//! The layout (where windows go, unit conversion) is pure and lives in [`geometry`]; every visual constant lives in
//! [`look`].

pub mod geometry;
#[cfg(all(test,not(windows)))]
#[path="win/fit_scope.rs"]
mod font_fit_scope_tests;
#[cfg(any(windows,test))]
mod capture_scope;
#[cfg(any(windows,test))]
mod strip_click;
pub mod input_clearance;
pub use input_clearance::{InputClearance, InputClearanceStatus};
pub mod line_size;
pub mod look;
pub mod pixel;
pub mod panel_input;
pub mod presentation;
pub use presentation::{HintPaint, Presentation, PresentationKind, PresentationStatus};
pub mod text_fade;

#[cfg(windows)]
mod win;

#[cfg(windows)]
pub use win::{Frame, IconHandle, InputClearHandle, Overlay, StartError, StartInfo, TextMeasure, alt_held, dark_theme, font_families, icon_spots};

pub use geometry::Rect;
pub use look::{LOOK, Look, Rgba};
pub use writepilot_core::suggest::Placement;

use std::time::Instant;

/// The field's font as UI Automation reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldFont {
    pub family: String,
    /// Size in typographic points; [`geometry::pt_to_px`] with the request's DPI gives pixels.
    pub size_pt: f32,
    /// 100..=900, 400 normal, 700 bold.
    pub weight: u16,
    pub italic: bool,
    /// Text colour; `None` draws the hint black at [`Look::inline_alpha`].
    pub color: Option<Rgba>,
    /// The field named no font: `family` is the first guess, the other default family is tried too,
    /// and the size comes from the field's own text and caret, not from `size_pt`.
    pub guessed: bool,
}

/// What to show.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    /// Window/process-scoped UIA field identity; zero disables cross-frame calibration reuse.
    pub field_id: u64,
    pub text: String,
    /// Caret rectangle, physical screen pixels.
    pub caret: Option<Rect>,
    /// Field rectangle, physical screen pixels.
    pub field: Rect,
    /// Effective DPI of the monitor with the caret (96 = 100 %).
    pub dpi: u32,
    pub font: Option<FieldFont>,
    pub placement: Placement,
    /// Rectangle of the caret's visual line (the field's text on it), physical screen pixels: the baseline, and its
    /// left edge is the text's left edge for a wrapped hint's next lines.
    pub line: Option<Rect>,
    /// Rectangle and text from the start of the caret's visual line to the caret: the font size is fitted so the text
    /// is as wide in the window's font as in the field.
    pub line_before: Option<(Rect, String)>,
    /// Step from the caret's line to the next one, pixels.
    pub line_step: Option<i32>,
    /// Fit the line's baseline to the screen's pixels before drawing; `None` draws by the caret
    /// rectangle alone.
    pub pixel_fit: Option<PixelFit>,
    /// Blank lines between the caret's line and the next line of the field's own text; `None` when no text follows
    /// below. A wrapped hint never reaches that text.
    pub free_lines_below: Option<u32>,
}

/// Hidden layout in the exact face used by the overlay. A native composer can reserve
/// `lines - 1` additional visual lines before a normal tracked show reveals any pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct WrapPlan {
    pub lines: u32,
    pub font_size_px: f32,
    /// Exact resolved face and horizontal calibration used by this layout.
    pub font: FieldFont,
    pub font_width_scale: f32,
}

/// How far the screen's pixels may move the line's baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FitRange {
    /// Half the font's line up or down and the whole of the caret's line rectangle, never more than the font's line
    /// ([`pixel::strip`]).
    Line,
    /// Anywhere in the field's height: Qt fields put the caret rectangle at the field's top, the text far below it.
    Field,
}

/// A request to fit the baseline by the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelFit {
    pub range: FitRange,
    /// Without a reliable fit the hint goes to the panel (in the system font) instead of the line: the caret
    /// rectangle alone is known to be wrong in such fields.
    pub required: bool,
}

/// One item of the list window: the lead column (the number, or the emoji) and the item text (the word, or the
/// emoji's short name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListRow {
    pub lead: String,
    pub main: String,
    /// The WritePilot mark in place of `main`: place 0 of the suggestion strip.
    pub mark: bool,
    /// `main` is an emoji, drawn in `Look::list_emoji_family` with colour glyphs (place 4 of the strip).
    pub emoji: bool,
}

/// A list to show under the caret or the selection.
#[derive(Debug, Clone, PartialEq)]
pub struct ListRequest {
    pub rows: Vec<ListRow>,
    /// The marked row (the one `Tab` takes), drawn on the marked background.
    pub selected: Option<usize>,
    /// The lead column holds emoji: drawn in `Look::list_emoji_family` with colour glyphs.
    pub emoji: bool,
    /// The suggestion strip: rows are places side by side, the lead a small place number; clicks
    /// on the places are reported (`Overlay::list_events`).
    pub strip: bool,
    /// What the list hangs under: the caret or the selection, physical screen pixels.
    pub anchor: Rect,
    /// Effective DPI of the monitor with the anchor.
    pub dpi: u32,
    /// The strip only: where the user dragged it (its panel's top-left corner, physical screen pixels); it shows
    /// there wherever the caret is, on the monitor holding that point; at the caret when no monitor holds it.
    pub at: Option<(i32, i32)>,
    /// Which show of the list this is (`writepilot_core::suggest::List::ticket`): a click on the strip is reported
    /// with the ticket of the strip it went down on (`Overlay::list_clicks`).
    pub ticket: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
}

/// A click on the field icon. Alt-click means a plain Tab; the overlay only
/// reports the click, the main-process loop acts on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IconClick {
    pub button: Button,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

/// How pixels reach the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Renderer {
    /// DirectComposition swap chain drawn by Direct2D on Direct3D 11.
    DComp,
    /// Layered window fed by `UpdateLayeredWindow`, same Direct2D picture (fallback).
    Layered,
}

impl Renderer {
    pub fn name(self) -> &'static str {
        match self {
            Renderer::DComp => "dcomp",
            Renderer::Layered => "layered",
        }
    }
}

/// State for Diagnostics.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    /// Current drawing method of the hint window (the list window reports its own in `Frame::list_renderer`).
    pub renderer: Renderer,
    /// DirectComposition runs on WARP (software Direct3D): no hardware device at the last (re)creation. While a hint
    /// is shown the overlay tries the hardware device again every 2 s.
    pub warp: bool,
    /// Why the hint window draws with the layered fallback, if it does.
    pub fallback_reason: Option<String>,
    /// Graphics device losses seen (device removed or reset, render target to recreate).
    pub device_losses: u32,
    /// Successful recreations of the devices after a loss.
    pub device_recreations: u32,
    /// Hint and list frames that reached the screen (hiding, the icon and device checks that drew nothing are not
    /// frames).
    pub frames: u64,
    /// Command (or the device check that redrew) to finished frame of the last hint or list frame, milliseconds.
    pub last_frame_ms: Option<f64>,
    /// When the last hint or list frame was finished.
    pub last_frame_at: Option<Instant>,
    /// Last error, if the last command or device check failed.
    pub last_error: Option<String>,
    /// Why the mirror panel has no blur under it: Windows 10, the layered fallback, or the step that
    /// failed. `None` while it blurs or before the first panel.
    pub backdrop_unavailable: Option<String>,
    /// Why the windows are not kept out of screenshots although that is asked: a Windows build below
    /// 10 2004, or the call that failed. `None` while it holds or is not asked.
    pub capture_exclusion_unavailable: Option<String>,
}
