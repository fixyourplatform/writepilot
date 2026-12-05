//! Units and layout of the suggestion display. Inside the application every position is in physical screen pixels;
//! this module is the one place where other units (typographic points, DIPs, client coordinates) become
//! physical pixels, and where the hint window, the mirror panel and the field icon get their screen rectangles.
//!
//! Pure arithmetic: the Windows side measures the text with DirectWrite and passes the numbers in.

use crate::look::Look;
pub use writepilot_core::suggest::Rect;

/// Typographic points (1/72 inch) to physical pixels at the monitor's DPI.
pub fn pt_to_px(pt: f32, dpi: u32) -> f32 {
    pt * dpi as f32 / 72.0
}

/// Device-independent pixels (1/96 inch) to physical pixels at the monitor's DPI.
pub fn dip_to_px(dip: f32, dpi: u32) -> f32 {
    dip * dpi as f32 / 96.0
}

/// A client-area rectangle to physical screen pixels, given the client origin in physical screen pixels (for
/// example the caret of `GetGUIThreadInfo`, which is relative to `hwndCaret`). The origin must be taken with the
/// calling thread Per-Monitor-V2 aware, otherwise Windows hands out scaled values.
pub fn client_to_screen(rect: Rect, client_origin: (i32, i32)) -> Rect {
    Rect { x: rect.x + client_origin.0, y: rect.y + client_origin.1, ..rect }
}

pub fn right(r: Rect) -> i32 {
    r.x + r.w
}

pub fn bottom(r: Rect) -> i32 {
    r.y + r.h
}

/// The field's own advance of a space, learned from spaces typed on one caret row of one field: the caret moves by
/// it. A substitute or even the field's family in DirectWrite can lay a space out narrower or wider than
/// the field does; drawn at our width, the rest of a hint jumps by the difference when the user types the space.
/// Only the latest field is kept, in memory; the text before the caret is held only to see what was typed.
#[derive(Default)]
pub struct SpaceAdvance {
    last: Option<(u64, Rect, String)>,
    learned: Option<(u64, i32, f32)>,
}

impl SpaceAdvance {
    /// Sees one drawn request; the learned advance for its field and caret height, if any.
    pub fn observe(&mut self, field_id: u64, caret: Option<Rect>, before: Option<&str>) -> Option<f32> {
        let (Some(caret), Some(before)) = (caret.filter(|_| field_id != 0), before) else {
            self.last = None;
            return None;
        };
        if let Some((id, old, prev)) = &self.last
            && *id == field_id && old.y == caret.y && old.h == caret.h
            && let Some(typed) = before.strip_prefix(prev.as_str())
            && !typed.is_empty() && typed.chars().all(|c| c == ' ' || c == '\u{a0}')
            && caret.x > old.x
        {
            self.learned = Some((field_id, caret.h, (caret.x - old.x) as f32 / typed.chars().count() as f32));
        }
        self.last = Some((field_id, caret, before.to_string()));
        self.learned.filter(|(id, h, _)| *id == field_id && *h == caret.h).map(|(_, _, px)| px)
    }
}

/// `window` shares no pixel with `field`: a panel there cannot cover a character typed into the field, whatever the
/// caret reported.
pub fn clear_of_field(window: Rect, field: Rect) -> bool {
    right(window) <= field.x || right(field) <= window.x || bottom(window) <= field.y || bottom(field) <= window.y
}

/// A panel that cannot cover a character typed into the field: clear of the field, or its body
/// wholly above the caret's row, where the field's own text before the caret confirms that row. A typed character lands
/// on that row or a later one; without text before the caret (an empty line, a Qt caret apart from its text) or
/// with the panel below the caret, the row is not proven and the panel stays unsafe.
pub fn panel_input_safe(placed: &Placed, field: Rect, caret: Option<Rect>, line_before: Option<Rect>) -> bool {
    if clear_of_field(placed.window, field) {
        return true;
    }
    let (Some(panel), Some(caret), Some(line)) = (placed.panel, caret, line_before) else { return false };
    let caret_mid = caret.y + caret.h / 2;
    !placed.below && line.y <= caret_mid && caret_mid < bottom(line) && bottom(panel) <= line.y
}

/// Stable composition host matching the application's visible window while the picture lies inside it. A picture
/// sticking out of the window gets only its own rows across the window's width (and its own): Window-mode capture
/// takes the host's bounds for the application's, so the host never makes the window look larger.
/// Without a usable application window only the picture itself is hosted, never the desktop.
pub fn composition_host(window: Option<Rect>, picture: Rect) -> Rect {
    let Some(window) = window.filter(|r| r.w > 0 && r.h > 0) else { return picture };
    if picture.x >= window.x && picture.y >= window.y && right(picture) <= right(window) && bottom(picture) <= bottom(window) {
        return window;
    }
    let x = window.x.min(picture.x);
    Rect { x, y: picture.y, w: right(window).max(right(picture)) - x, h: picture.h }
}

/// A rectangle given by its edges (left, top, right, bottom), as UI Automation and Win32 `RECT` give it, already in
/// physical screen pixels (the system layer reads Per-Monitor-V2 aware). An inverted edge pair gives zero size.
pub fn from_edges(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
    Rect { x: left, y: top, w: (right - left).max(0), h: (bottom - top).max(0) }
}

/// GDI-compatible line metrics of the field's font at its pixel size: the field controls draw with GDI, and their
/// caret rectangle starts at the line top, so the baseline is the caret top plus the ascent (measured).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FontLine {
    pub ascent: f32,
    /// Ascent plus descent.
    pub line: f32,
    /// Height of a capital letter above the baseline (0 when the font does not say): the strip centres its text by
    /// it, as the ascent holds room for accents above the capitals.
    pub cap: f32,
}

/// The suggestion text as DirectWrite laid it out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextBox {
    /// Widest line including trailing spaces.
    pub width: f32,
    /// All lines.
    pub height: f32,
    /// Baseline of the first line from the top of the layout.
    pub baseline: f32,
    pub lines: u32,
}

/// A visible text fragment, relative to the small picture (never the transparent desktop host).
/// The tint and the blur use these same bounds; joining wrapped lines into one rectangle would cover typed text
/// before the first line's caret and the empty space after shorter lines.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fragment {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Fragment {
    pub fn on_screen(self, window: Rect) -> Rect {
        Rect {
            x: window.x + self.x.floor() as i32,
            y: window.y + self.y.floor() as i32,
            w: (self.x + self.w).ceil() as i32 - self.x.floor() as i32,
            h: (self.y + self.h).ceil() as i32 - self.y.floor() as i32,
        }
    }
}

/// Only the visible part of each laid line can have a backdrop. Empty lines and lines below the wrap-height limit
/// have none; a word wider than the field stops at the same edge as its clipped glyphs.
pub fn inline_fragments(window: Rect, lines: impl IntoIterator<Item = ((f32, f32), TextBox)>) -> Vec<Fragment> {
    lines.into_iter().filter_map(|((x, y), text)| {
        if ![x, y, text.width, text.height].iter().all(|v| v.is_finite()) || text.width <= 0.0 || text.height <= 0.0 {
            return None;
        }
        let (l, t) = (x.max(0.0), y.max(0.0));
        let (r, b) = ((x + text.width.ceil()).min(window.w as f32), (y + text.height.ceil()).min(window.h as f32));
        (r > l && b > t).then_some(Fragment { x: l, y: t, w: r - l, h: b - t })
    }).collect()
}

/// Where one picture goes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placed {
    /// The window, screen pixels.
    pub window: Rect,
    /// The mirror panel without its shadow, screen pixels.
    pub panel: Option<Rect>,
    /// Panel border width, pixels (0 for the hint in the line).
    pub border: i32,
    /// Panel shadow width and downward offset, pixels.
    pub shadow: (i32, i32),
    /// Top-left of the text layout, relative to the window.
    pub text_origin: (f32, f32),
    /// Baseline of the first line, screen pixels.
    pub baseline_y: i32,
    /// The panel is below the field (no room above it on the monitor).
    pub below: bool,
}

fn em(size_px: f32, k: f32) -> f32 {
    size_px * k
}

fn round_up(value: i32, step: i32) -> i32 {
    if step <= 1 { value } else { (value + step - 1).div_euclid(step) * step }
}

/// Caret heights within this share of the font's line count as the line box of the text (browsers): the font's line
/// is centred in it (CSS half-leading). Other heights (`EDIT` gives 33 or 44 px for the same 44 px line) keep the
/// measured rule: caret top plus ascent.
const LINE_BOX_TOLERANCE: f32 = 0.15;

/// Scale text horizontally around its own origin, then apply the surface's atlas transform.
pub(crate) fn text_width_transform(base:[f32;6],origin_x:f32,scale:f32)->[f32;6] {
    if scale==1.0 { return base; }
    let dx=origin_x*(1.0-scale);
    [base[0]*scale,base[1]*scale,base[2],base[3],base[4]+dx*base[0],base[5]+dx*base[1]]
}

/// Baseline of the field's text from the caret rectangle, screen pixels.
pub fn baseline(caret: Rect, font: FontLine) -> i32 {
    let h = caret.h as f32;
    let leading = if (h - font.line).abs() <= font.line * LINE_BOX_TOLERANCE { (h - font.line) / 2.0 } else { 0.0 };
    caret.y + (leading + font.ascent).round() as i32
}

/// Top and bottom of the window around one font line on `baseline_y`, never smaller than the caret.
fn line_span(caret: Rect, baseline_y: i32, font: FontLine, pad: i32) -> (i32, i32) {
    let glyph_top = baseline_y - font.ascent.round() as i32;
    let top = caret.y.min(glyph_top) - pad;
    let bottom = (caret.y + caret.h).max(glyph_top + font.line.round() as i32) + pad;
    (top, bottom)
}

/// The hint in the line: the text starts at the caret's x and sits on the field's baseline from the caret
/// ([`baseline`]). The window is the text's width plus a small margin for glyph overhang, no wider.
pub fn inline(caret: Rect, size_px: f32, font: FontLine, text: TextBox, look: &Look) -> Placed {
    let pad = em(size_px, look.inline_pad_em).ceil() as i32;
    let baseline_y = baseline(caret, font);
    let (top, bottom) = line_span(caret, baseline_y, font, pad);
    let width = round_up(text.width.ceil() as i32 + 2 * pad, look.inline_width_step_px);
    Placed {
        window: Rect { x: caret.x, y: top, w: width, h: bottom - top },
        panel: None,
        border: 0,
        shadow: (0, 0),
        text_origin: (0.0, (baseline_y - top) as f32 - text.baseline),
        baseline_y,
        below: false,
    }
}

/// The field's font size checked against its caret. UI Automation reports the size the page or the
/// application asked for, without its zoom (a test page with a CSS zoom of 0.875 and the browser at 90 % still
/// report 12 pt), while Chromium's caret is the rendered font's ascent plus descent. When the caret height is within
/// `CARET_CALIBRATION` of the font's line at `size_px` but differs by more than `CARET_NOISE`, the size is scaled by
/// their ratio; outside that range the caret is not the font's line (an `EDIT` field gives the em, 33 px for a 44 px
/// line) and the size stays. Ceiling: zooms below 80 % or above 125 % are not corrected.
pub fn calibrated_size(size_px: f32, line_px: f32, caret_h: i32) -> f32 {
    if line_px <= 0.0 || caret_h <= 0 {
        return size_px;
    }
    let r = caret_h as f32 / line_px;
    if (CARET_CALIBRATION.0..=CARET_CALIBRATION.1).contains(&r) && (r - 1.0).abs() > CARET_NOISE {
        size_px * r
    } else {
        size_px
    }
}

/// Caret height to font line ratios taken as a zoom of the field's text.
pub const CARET_CALIBRATION: (f32, f32) = (0.8, 1.25);
/// Below this share the difference is rounding of the caret, not a zoom.
pub const CARET_NOISE: f32 = 0.03;

/// Lines of a hint too long for the rest of the caret's line (word wrapping in the
/// same window and font, the first line indented to the caret): the first line holds `first` pixels, every next
/// one `rest`. Breaks after spaces, like the field's own text; a word wider than a whole line stays whole on its
/// own line (never cut). The first line is empty when not even the first word fits after the caret. `width`
/// measures a piece in the field's font; trailing spaces do not count against the line.
pub fn wrap_words(text: &str, first: f32, rest: f32, mut width: impl FnMut(&str) -> f32) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split_inclusive(' ') {
        let k = lines.len() - 1;
        let cap = if k == 0 { first } else { rest };
        let line = &mut lines[k];
        let candidate = format!("{line}{word}");
        let fits = width(candidate.trim_end()) <= cap;
        if fits || (line.is_empty() && k > 0) {
            *line = candidate;
        } else {
            lines.push(word.to_owned());
        }
    }
    lines
}

/// The field holds one line (the field's height is below two line heights, the line height
/// measured in the hint's font). Such a field gets no wrapping.
pub fn is_single_line(field_h: i32, line_px: f32) -> bool {
    (field_h as f32) < 2.0 * line_px
}

/// Next lines' indent from the window's left edge : the text's left edge minus
/// the window's, only when above 0 and below 50 pt; otherwise 0, from the field's frame.
pub const HEAD_INDENT_MAX_PT: f32 = 50.0;
/// The same indent is kept on the right when below 30 pt.
pub const TAIL_INDENT_MAX_PT: f32 = 30.0;
/// The window reaches this far below the caret's line (height of the caret rectangle plus 100 pt, not
/// growing with the number of lines; lower lines are cut by the window's edge).
pub const WRAP_BELOW_PT: f32 = 100.0;

/// (head, tail) indents of a wrapped hint, pixels, from the window's left edge and the text's left edge.
pub fn wrap_indents(window_x: i32, text_left: Option<i32>, dpi: u32) -> (i32, i32) {
    let Some(left) = text_left else { return (0, 0) };
    let v = left - window_x;
    let head = if v > 0 && (v as f32) < pt_to_px(HEAD_INDENT_MAX_PT, dpi) { v } else { 0 };
    let tail = if head > 0 && (v as f32) < pt_to_px(TAIL_INDENT_MAX_PT, dpi) { v } else { 0 };
    (head, tail)
}

/// First line's start from the window's left edge: the caret's right edge, plus
/// 1 pt for a caret of zero width.
pub fn first_indent(caret: Rect, window_x: i32, dpi: u32) -> i32 {
    let k = if caret.w == 0 { pt_to_px(1.0, dpi).round() as i32 } else { 0 };
    caret.x + caret.w + k - window_x
}

/// The hint wrapped over several lines in a multi-line field: the lines are
/// laid in the field (`frame`, already clipped to the monitor), the first from `first_x`, the next ones from `head`,
/// `step` pixels apart. The window covers only the lines drawn: from the caret's line down to the
/// last line, never below the caret's bottom plus [`WRAP_BELOW_PT`] (lower lines are cut there),
/// and from the leftmost to the rightmost line, never beyond the frame's right edge. `boxes` are the laid lines.
/// Returns the window and the top-left of every line's layout relative to the window.
#[allow(clippy::too_many_arguments)] // caret, frame, indents, step, font size and metrics, each separate
pub fn inline_wrapped(
    caret: Rect,
    frame: Rect,
    first_x: i32,
    head: i32,
    step: i32,
    size_px: f32,
    dpi: u32,
    font: FontLine,
    boxes: &[TextBox],
    look: &Look,
) -> (Placed, Vec<(f32, f32)>) {
    let pad = em(size_px, look.inline_pad_em).ceil() as i32;
    let baseline_y = baseline(caret, font);
    let (top, _) = line_span(caret, baseline_y, font, pad);
    let first = boxes.first().copied().unwrap_or(TextBox { width: 0.0, height: font.line, baseline: font.ascent, lines: 1 });
    let n = boxes.len().max(1) as i32;
    let limit = caret.y + caret.h + pt_to_px(WRAP_BELOW_PT, dpi).round() as i32;
    let last_bottom = baseline_y + (n - 1) * step + (font.line - font.ascent).ceil() as i32 + pad;
    let bottom = last_bottom.min(limit).max(caret.y + caret.h);
    let x_of = |k: i32| if k == 0 { first_x } else { head };
    let left = (0..n).map(x_of).min().unwrap_or(first_x) - pad;
    let widest = (0..n).zip(boxes.iter().map(|b| b.width.ceil() as i32).chain(std::iter::repeat(0)));
    let right = (widest.map(|(k, w)| x_of(k) + w).max().unwrap_or(first_x) + pad).min(frame.w).max(left + 1);
    let y0 = (baseline_y - top) as f32 - first.baseline;
    let origins: Vec<(f32, f32)> = (0..n).map(|k| ((x_of(k) - left) as f32, y0 + (k * step) as f32)).collect();
    let placed = Placed {
        window: Rect { x: frame.x + left, y: top, w: right - left, h: bottom - top },
        panel: None,
        border: 0,
        shadow: (0, 0),
        text_origin: origins[0],
        baseline_y,
        below: false,
    };
    (placed, origins)
}

/// A fade of a window's opacity: from `from` to `to` in `secs` seconds, slowing down towards the end
/// (quadratic ease-out, `v = from + d·(2u − u²)`, `u` the share of the time gone).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fade {
    pub from: f32,
    pub to: f32,
    pub secs: f32,
}

impl Fade {
    /// A fade to `to` from `from` whose length is `full` seconds for the whole way between 0 and 1: a fade that
    /// starts half way (a new suggestion while the old one fades out) takes half the time, so the speed is the same.
    pub fn towards(from: f32, to: f32, full: f32) -> Fade {
        Fade { from, to, secs: full * (to - from).abs() }
    }

    /// The opacity `elapsed` seconds after the start.
    pub fn at(&self, elapsed: f32) -> f32 {
        if self.secs <= 0.0 || elapsed >= self.secs {
            return self.to;
        }
        let u = (elapsed / self.secs).max(0.0);
        self.from + (self.to - self.from) * (2.0 * u - u * u)
    }

    /// The same curve as a cubic of the time in seconds, as `IDCompositionAnimation::AddCubic` takes it: constant,
    /// linear, quadratic and cubic coefficients.
    pub fn cubic(&self) -> (f32, f32, f32, f32) {
        if self.secs <= 0.0 {
            return (self.to, 0.0, 0.0, 0.0);
        }
        let d = self.to - self.from;
        (self.from, 2.0 * d / self.secs, -d / (self.secs * self.secs), 0.0)
    }
}

/// How many of `n` wrapped lines fit above the field's bottom edge: line `k` sits on the caret's
/// baseline plus `k` steps and
/// fits when its descent ends at or above `field_bottom`. 0: not even the first line fits (the caller takes the panel).
pub fn lines_within(caret: Rect, font: FontLine, step: i32, field_bottom: i32, n: usize) -> usize {
    let first = baseline(caret, font) + (font.line - font.ascent).ceil() as i32;
    (0..n).take_while(|&k| first + k as i32 * step <= field_bottom).count()
}

/// How many of a wrapped hint's `lines` are drawn: no more than `within` (the lines above the field's bottom edge,
/// [`lines_within`]) and no more than the caret's line plus `free_below` blank lines, so the hint never covers the
/// field's own text on the lines below. 0 (the caller takes the panel) when nothing visible is left:
/// no line fits, or only the first one does and not even the hint's first word fits after the caret.
pub fn wrapped_lines_shown(lines: &[String], within: usize, free_below: Option<u32>) -> usize {
    let room = free_below.map_or(usize::MAX, |free| (free as usize).saturating_add(1));
    let shown = within.min(room).min(lines.len());
    if lines.iter().take(shown).all(|line| line.trim().is_empty()) { 0 } else { shown }
}

/// The field's font size fitted to its own text: `measured` is the width of the text before the caret
/// in the window's font at `size_px`, `rect_w` the width of its rectangle in the field. `None` (the caller falls back
/// to [`calibrated_size`]) for a text of fewer than [`FIT_MIN_CHARS`] characters or narrower than [`FIT_MIN_EM`] ems:
/// with whole-pixel edges a short text gives a noisy ratio (1 px of 30 px is 3 %).
pub fn size_from_text(size_px: f32, measured: f32, rect_w: i32, chars: usize) -> Option<f32> {
    if chars < FIT_MIN_CHARS || measured <= 0.0 || (rect_w as f32) < FIT_MIN_EM * size_px {
        return None;
    }
    Some(size_px * rect_w as f32 / measured)
}

/// Fewest characters before the caret for [`size_from_text`].
pub const FIT_MIN_CHARS: usize = 4;
/// Narrowest text before the caret for [`size_from_text`], in ems of the reported size.
pub const FIT_MIN_EM: f32 = 3.0;

/// Text the mirror panel shows: the hint without its leading whitespace. After the caret the leading space separates
/// the hint from the typed word; in the panel it would only indent the first line, so the panel's left padding would
/// differ between lines and from the right one. Accepting the hint still inserts the whole text.
pub fn mirror_text(text: &str) -> &str {
    text.trim_start()
}

/// Width at which the mirror panel wraps its text: the field's width (never narrower than `mirror_min_width_em`,
/// never wider than the monitor) minus the panel's padding. The text is wrapped, never cut.
pub fn mirror_wrap_width(field: Rect, screen: Rect, size_px: f32, look: &Look) -> f32 {
    let pad_x = em(size_px, look.mirror_pad_x_em).round();
    let outer = (field.w as f32).max(em(size_px, look.mirror_min_width_em)).min(screen.w as f32);
    (outer - 2.0 * pad_x).max(size_px)
}

/// The mirror panel above the caret's line (above the field if the caret is unknown): left edge at the
/// caret (the field's left edge if the caret is unknown), moved left as far as needed to stay inside the field and the
/// monitor; below the caret's line when the monitor has no room above it. Like a suggestion that
/// does not fit, it hangs at the caret rectangle, not at the field's frame: in a tall field the frame's top may be
/// many lines away from the caret.
#[allow(clippy::too_many_arguments)] // every input is a separate measured quantity; a struct would only rename them
pub fn mirror(
    caret: Option<Rect>,
    field: Rect,
    screen: Rect,
    size_px: f32,
    dpi: u32,
    font: FontLine,
    text: TextBox,
    look: &Look,
) -> Placed {
    let pad_x = em(size_px, look.mirror_pad_x_em).round() as i32;
    let pad_y = em(size_px, look.mirror_pad_y_em).round() as i32;
    let gap = (em(size_px, look.mirror_gap_em).round() as i32).max(look.mirror_gap_min_px);
    let border = (em(size_px, look.mirror_border_em).round() as i32).max(1);
    let shadow = dip_to_px(look.mirror_shadow_dip, dpi).round() as i32;
    let offset = if shadow > 0 { dip_to_px(look.mirror_shadow_offset_dip, dpi).round() as i32 } else { 0 };
    let content_h = if text.lines <= 1 { font.line.round() as i32 } else { text.height.ceil() as i32 };
    let (w, h) = (text.width.ceil() as i32 + 2 * pad_x, content_h + 2 * pad_y);

    let mut x = caret.map_or(field.x, |c| c.x);
    let right_limit = right(field).min(right(screen));
    if x + w > right_limit {
        x = right_limit - w;
    }
    x = x.min(right(screen) - w).max(screen.x);

    // the caret's line inside the field; the field itself when the caret is unknown
    let (top, low) = match caret {
        Some(c) => (c.y.clamp(field.y, bottom(field)), bottom(c).clamp(field.y, bottom(field))),
        None => (field.y, bottom(field)),
    };
    let mut y = top - gap - h;
    let mut below = false;
    if y - shadow < screen.y {
        y = low + gap;
        below = true;
        if y + h + shadow + offset > bottom(screen) {
            y = (bottom(screen) - h).max(screen.y);
        }
    }
    let panel = Rect { x, y, w, h };
    Placed {
        window: Rect { x: x - shadow, y: y - shadow, w: w + 2 * shadow, h: h + 2 * shadow + offset },
        panel: Some(panel),
        border,
        shadow: (shadow, offset),
        text_origin: ((shadow + pad_x) as f32, (shadow + pad_y) as f32 + font.ascent.round() - text.baseline),
        baseline_y: y + pad_y + font.ascent.round() as i32,
        below,
    }
}

/// The icon next to the field: left of the field with `icon_gap_dip` between, its top `icon_gap_dip` below the
/// field's top. When the monitor has no room on the left, right of the field; on neither side, inside the field's
/// left edge (clipping the window to the monitor instead could leave nothing of it visible).
pub fn icon(field: Rect, screen: Rect, dpi: u32, look: &Look) -> Rect {
    let size = dip_to_px(look.icon_size_dip, dpi).round() as i32;
    let gap = dip_to_px(look.icon_gap_dip, dpi).round() as i32;
    let mut x = field.x - gap - size;
    if x < screen.x {
        x = right(field) + gap;
        if x + size > right(screen) {
            x = field.x.max(screen.x) + gap;
        }
    }
    let y = (field.y + gap).min(bottom(screen) - size).max(screen.y);
    Rect { x: x.min(right(screen) - size).max(screen.x), y, w: size, h: size }
}

/// The place of the icon at a field: one place, outside the
/// field above it, the icon's right edge at the field's right edge, its bottom `icon_gap_dip` above the field's top —
/// not on the field's edge. `window` is the application's top-level window without its shadow, when known: the field is
/// first clipped to it. The place counts only
/// when its whole clearance ([`icon_clearance`]: the icon with `icon_gap_dip` around it on the left, top and right)
/// lies inside the window and on a monitor; otherwise there is no place and no icon at this field ("полностью скрывать
/// в узких местах"). Whether the application uses the clearance for its own controls is asked by
/// [`first_free_spot`]. The result is a list of at most one place, as [`first_free_spot`] takes it.
pub fn icon_spots(field: Rect, screen: Rect, window: Option<Rect>, dpi: u32, look: &Look) -> Vec<Rect> {
    icon_spots_on(field, |r| inside(r, screen), window, dpi, look)
}

/// `r` lies wholly inside `area`.
fn inside(r: Rect, area: Rect) -> bool {
    r.x >= area.x && r.y >= area.y && right(r) <= right(area) && bottom(r) <= bottom(area)
}

/// What around the icon at `spot` must be free of the application's controls and inside its window: the icon with
/// `icon_gap_dip` on its left, top and right. Below it the gap to the field is already part of the place.
pub fn icon_clearance(spot: Rect, dpi: u32, look: &Look) -> Rect {
    let gap = dip_to_px(look.icon_gap_dip, dpi).round() as i32;
    Rect { x: spot.x - gap, y: spot.y - gap, w: spot.w + 2 * gap, h: spot.h + gap }
}

/// [`icon_spots`] with `on_monitor` telling whether a rectangle lies wholly on some monitor — any of them, not only the
/// one under the field's centre (a window across two monitors has room on the other one).
pub fn icon_spots_on(field: Rect, on_monitor: impl Fn(Rect) -> bool, window: Option<Rect>, dpi: u32, look: &Look) -> Vec<Rect> {
    let size = dip_to_px(look.icon_size_dip, dpi).round() as i32;
    let gap = dip_to_px(look.icon_gap_dip, dpi).round() as i32;
    let field = match window {
        Some(w) => match overlap(field, w) {
            Some(clipped) => clipped,
            None => return Vec::new(),
        },
        None => field,
    };
    let spot = Rect { x: right(field) - size, y: field.y - gap - size, w: size, h: size };
    let clearance = icon_clearance(spot, dpi, look);
    if field.w < size || !on_monitor(clearance) || window.is_some_and(|w| !inside(clearance, w)) {
        return Vec::new();
    }
    vec![spot]
}

/// The icon keeps its place at a field while the field's rectangle stays within this many pixels on every edge: UI
/// Automation tells the same field 1–2 px apart between readings, and each new rectangle asked the
/// application again whether the place is free.
pub const ICON_STEADY_PX: i32 = 2;

/// `a` and `b` are the same field rectangle for the icon's place ([`ICON_STEADY_PX`]).
pub fn same_icon_field(a: Rect, b: Rect) -> bool {
    (a.x - b.x).abs() <= ICON_STEADY_PX
        && (a.y - b.y).abs() <= ICON_STEADY_PX
        && (right(a) - right(b)).abs() <= ICON_STEADY_PX
        && (bottom(a) - bottom(b)).abs() <= ICON_STEADY_PX
}

/// The part of `a` inside `b`; none when they do not overlap.
fn overlap(a: Rect, b: Rect) -> Option<Rect> {
    let (l, t) = (a.x.max(b.x), a.y.max(b.y));
    let (r, btm) = (right(a).min(right(b)), bottom(a).min(bottom(b)));
    (r > l && btm > t).then(|| Rect { x: l, y: t, w: r - l, h: btm - t })
}

/// The first of the places [`icon_spots`] that `free` finds free (`free` is asked about the place; the caller checks
/// its [`icon_clearance`]); none when every place is taken: the icon is not shown at that field then.
pub fn first_free_spot(spots: &[Rect], mut free: impl FnMut(Rect) -> bool) -> Option<Rect> {
    spots.iter().copied().find(|&r| free(r))
}

/// One item of a list as DirectWrite measured it: the lead column (number or emoji) and the item text, pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ListItemSize {
    pub lead: f32,
    pub main: f32,
    /// The strip's place of the WritePilot mark: as wide as its own number and mark, narrower than the words.
    pub narrow: bool,
}

/// Where the list window goes and where its items are.
#[derive(Debug, Clone, PartialEq)]
pub struct ListPlaced {
    /// The window, screen pixels (the panel and its shadow).
    pub window: Rect,
    /// The panel without its shadow, screen pixels.
    pub panel: Rect,
    /// Border width, pixels.
    pub border: i32,
    /// Shadow width and downward offset, pixels.
    pub shadow: (i32, i32),
    /// Each item's box (the marked item's background), relative to the window.
    pub items: Vec<Rect>,
    /// Left edges of the lead column and of the item text, relative to the window.
    pub lead_x: f32,
    pub main_x: f32,
    /// The same for every item, in item order: one pair repeated in a list, each place's own in the strip.
    pub columns: Vec<(f32, f32)>,
    /// The strip's thin lines between places: their middle, relative to the window; none in a list.
    pub separators: Vec<f32>,
    /// Baseline of the text from the top of an item box.
    pub baseline: f32,
    /// The panel is above the anchor (no room below it on the monitor).
    pub above: bool,
}

/// The list window under `anchor` (the caret, or the selection): the panel's left edge at the anchor's left edge,
/// its top `list_gap_dip` below the anchor; above the anchor when the monitor has no room below; moved left and
/// down as far as needed to stay on the monitor. `font` is the list font's line, `size_px` its size.
pub fn list(anchor: Rect, screen: Rect, size_px: f32, dpi: u32, font: FontLine, items: &[ListItemSize], look: &Look) -> ListPlaced {
    let pad_x = em(size_px, look.list_pad_x_em).round() as i32;
    let pad_y = em(size_px, look.list_pad_y_em).round() as i32;
    let item_pad_x = em(size_px, look.list_item_pad_x_em).round() as i32;
    let item_pad_y = em(size_px, look.list_item_pad_y_em).round() as i32;
    let column_gap = em(size_px, look.list_column_gap_em).round() as i32;
    let gap = (dip_to_px(look.list_gap_dip, dpi).round() as i32).max(1);
    let border = (dip_to_px(look.list_border_dip, dpi).round() as i32).max(1);
    let shadow = dip_to_px(look.list_shadow_dip, dpi).round() as i32;
    let offset = if shadow > 0 { dip_to_px(look.list_shadow_offset_dip, dpi).round() as i32 } else { 0 };
    let lead_w = items.iter().map(|i| i.lead).fold(0.0f32, f32::max).ceil() as i32;
    let main_w = items.iter().map(|i| i.main).fold(0.0f32, f32::max).ceil() as i32;
    let lead_gap = if lead_w > 0 { column_gap } else { 0 };
    let item_w = 2 * item_pad_x + lead_w + lead_gap + main_w;
    let item_h = font.line.round() as i32 + 2 * item_pad_y;
    let w = (item_w + 2 * pad_x).max(em(size_px, look.list_min_width_em).round() as i32);
    let h = 2 * pad_y + item_h * items.len() as i32;

    let (x, y, above) = hang(anchor, screen, w, h, gap, shadow + offset);
    let rows = items.len();
    let items = (0..items.len() as i32)
        .map(|i| Rect { x: shadow + pad_x, y: shadow + pad_y + i * item_h, w: w - 2 * pad_x, h: item_h })
        .collect();
    let lead_x = (shadow + pad_x + item_pad_x) as f32;
    let main_x = lead_x + (lead_w + lead_gap) as f32;
    ListPlaced {
        window: Rect { x: x - shadow, y: y - shadow, w: w + 2 * shadow, h: h + 2 * shadow + offset },
        panel: Rect { x, y, w, h },
        border,
        shadow: (shadow, offset),
        items,
        lead_x,
        main_x,
        columns: vec![(lead_x, main_x); rows],
        separators: Vec::new(),
        baseline: item_pad_y as f32 + font.ascent.round(),
        above,
    }
}

/// Where a panel `w` × `h` goes under `anchor`: its left edge at the anchor's, `gap` below it, above the anchor when
/// the monitor has no room below (`below` more pixels of shadow count), moved left and down to stay on the monitor.
fn hang(anchor: Rect, screen: Rect, w: i32, h: i32, gap: i32, below: i32) -> (i32, i32, bool) {
    let x = anchor.x.min(right(screen) - w).max(screen.x);
    let mut y = bottom(anchor) + gap;
    let mut above = false;
    if y + h + below > bottom(screen) {
        y = anchor.y - gap - h;
        above = true;
    }
    (x, y.max(screen.y), above)
}

/// The suggestion strip under `anchor`, placed as a list ([`list`]), or with its panel's top-left
/// corner at `pinned` (a point the user dragged it to, on monitor `screen`), moved only as far as needed to stay on
/// that monitor. Its places in one row: each word place as wide as the widest of them (places of equal weight), the
/// place of the mark (`narrow`) as wide as its own number and mark. In
/// every place the number (`lead`, 0
/// without numbers) and the content (`main`) go as one group centred across, and the capitals of the text centred
/// up and down (`FontLine::cap`); a thin line between neighbouring places.
pub fn strip(anchor: Rect, pinned: Option<(i32, i32)>, screen: Rect, size_px: f32, dpi: u32, font: FontLine, items: &[ListItemSize], look: &Look) -> ListPlaced {
    let pad_x = em(size_px, look.list_pad_x_em).round() as i32;
    let pad_y = em(size_px, look.list_pad_y_em).round() as i32;
    let item_pad_x = em(size_px, look.list_item_pad_x_em).round() as i32;
    let item_pad_y = em(size_px, look.list_item_pad_y_em).round() as i32;
    let number_gap = em(size_px, look.strip_number_gap_em).round() as i32;
    let gap = (dip_to_px(look.list_gap_dip, dpi).round() as i32).max(1);
    let border = (dip_to_px(look.list_border_dip, dpi).round() as i32).max(1);
    let shadow = dip_to_px(look.list_shadow_dip, dpi).round() as i32;
    let offset = if shadow > 0 { dip_to_px(look.list_shadow_offset_dip, dpi).round() as i32 } else { 0 };
    let content = |i: &ListItemSize| {
        let lead = i.lead.ceil() as i32;
        lead + if lead > 0 { number_gap } else { 0 } + i.main.ceil() as i32
    };
    let word_w = items.iter().filter(|i| !i.narrow).map(|i| 2 * item_pad_x + content(i)).max().unwrap_or(0);
    let widths: Vec<i32> = items.iter().map(|i| if i.narrow { 2 * item_pad_x + content(i) } else { word_w }).collect();
    let item_h = font.line.round() as i32 + 2 * item_pad_y;
    let w = 2 * pad_x + widths.iter().sum::<i32>();
    let h = 2 * pad_y + item_h;
    let (x, y, above) = match pinned {
        Some(at) => {
            let (x, y) = pin(at, screen, w, h + shadow + offset);
            (x, y, false)
        }
        None => hang(anchor, screen, w, h, gap, shadow + offset),
    };
    let left = shadow + pad_x;
    let mut cells: Vec<Rect> = Vec::with_capacity(items.len());
    let mut cx = left;
    for &cw in &widths {
        cells.push(Rect { x: cx, y: shadow + pad_y, w: cw, h: item_h });
        cx += cw;
    }
    let columns = cells
        .iter()
        .zip(items)
        .map(|(c, i)| {
            let lead_x = (c.x + (c.w - content(i)) / 2) as f32;
            let lead = i.lead.ceil() as i32;
            (lead_x, lead_x + (lead + if lead > 0 { number_gap } else { 0 }) as f32)
        })
        .collect::<Vec<_>>();
    let (lead_x, main_x) = columns.first().copied().unwrap_or((left as f32, left as f32));
    // the capitals in the middle of the place: the ascent above them is room for accents, so a baseline under the
    // whole ascent put the text low in the place
    let baseline = if font.cap > 0.0 { ((item_h as f32 + font.cap) / 2.0).round() } else { item_pad_y as f32 + font.ascent.round() };
    ListPlaced {
        window: Rect { x: x - shadow, y: y - shadow, w: w + 2 * shadow, h: h + 2 * shadow + offset },
        panel: Rect { x, y, w, h },
        border,
        shadow: (shadow, offset),
        separators: cells.iter().skip(1).map(|c| c.x as f32).collect(),
        items: cells,
        lead_x,
        main_x,
        columns,
        baseline,
        above,
    }
}

/// Where a panel `w` × `h` with its top-left corner wanted at `at` goes on monitor `screen`: moved left and up as far
/// as needed to end on the monitor, then right and down to start on it.
pub fn pin(at: (i32, i32), screen: Rect, w: i32, h: i32) -> (i32, i32) {
    (at.0.min(right(screen) - w).max(screen.x), at.1.min(bottom(screen) - h).max(screen.y))
}

/// The monitor the strip goes on when the user dragged it to `saved` (its panel's top-left corner): the monitor that
/// holds the point (`monitor_at`, `None` when no monitor does). `None`, the strip hangs at the caret: the monitor was
/// unplugged or the resolution changed; the saved point stays, and counts again once a monitor holds it.
pub fn strip_monitor(saved: Option<(i32, i32)>, monitor_at: impl Fn(i32, i32) -> Option<Rect>) -> Option<((i32, i32), Rect)> {
    let at = saved?;
    monitor_at(at.0, at.1).map(|m| (at, m))
}

/// The strip's lines to draw: every line between places except the two at the edges of the marked
/// place, whose background already sets it apart; line `i` lies between places `i` and `i + 1`.
pub fn strip_separators(placed: &ListPlaced, selected: Option<usize>) -> Vec<f32> {
    placed
        .separators
        .iter()
        .enumerate()
        .filter(|&(i, _)| selected.is_none_or(|s| s != i && s != i + 1))
        .map(|(_, &x)| x)
        .collect()
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::look::LOOK;

    const SCREEN: Rect = Rect { x: 0, y: 0, w: 3044, h: 1641 };
    /// Segoe UI 11 pt at 216 dpi (33 px), GDI ascent and line rounded as measured.
    const SEGOE_216: FontLine = FontLine { ascent: 36.0, line: 44.0, cap: 0.0 };
    const ONE_LINE: TextBox = TextBox { width: 140.2, height: 44.3, baseline: 35.5, lines: 1 };

    #[test]
    fn mirror_text_drops_the_leading_space_so_every_line_starts_at_the_padding() {
        assert_eq!(mirror_text(" которая не помещается в строку тем же шрифтом"), "которая не помещается в строку тем же шрифтом");
        assert_eq!(mirror_text(" \t две строки "), "две строки ");
        assert_eq!(mirror_text("слово"), "слово");
        assert_eq!(mirror_text("   "), "");
    }

    #[test]
    fn edges_become_origin_and_size() {
        assert_eq!(from_edges(100, 50, 103, 94), Rect { x: 100, y: 50, w: 3, h: 44 });
        assert_eq!(from_edges(100, 50, 100, 94), Rect { x: 100, y: 50, w: 0, h: 44 });
        assert_eq!(from_edges(100, 50, 90, 40), Rect { x: 100, y: 50, w: 0, h: 0 });
    }

    #[test]
    fn points_and_dips_to_physical_pixels_at_96_144_216() {
        assert_eq!(pt_to_px(11.0, 96), 11.0 * 96.0 / 72.0);
        assert_eq!(pt_to_px(11.0, 144), 22.0);
        assert_eq!(pt_to_px(11.0, 216), 33.0);
        assert_eq!(pt_to_px(12.0, 96), 16.0);
        assert_eq!(dip_to_px(16.0, 96), 16.0);
        assert_eq!(dip_to_px(16.0, 144), 24.0);
        assert_eq!(dip_to_px(16.0, 216), 36.0);
    }

    #[test]
    fn client_rect_moves_by_the_physical_origin_including_negative_monitors() {
        let r = Rect { x: 7, y: 11, w: 2, h: 18 };
        assert_eq!(client_to_screen(r, (100, 200)), Rect { x: 107, y: 211, w: 2, h: 18 });
        assert_eq!(client_to_screen(r, (-1920, -40)), Rect { x: -1913, y: -29, w: 2, h: 18 });
    }

    #[test]
    fn inline_baseline_is_caret_top_plus_ascent_and_text_starts_at_the_caret() {
        let caret = Rect { x: 361, y: 200, w: 0, h: 44 };
        let p = inline(caret, 33.0, SEGOE_216, TextBox { width: 200.4, ..ONE_LINE }, &LOOK);
        // Margin 0.1 em = 4 px; the window is the text's width (201 px) plus the margins, no step.
        assert_eq!(p.window, Rect { x: 361, y: 196, w: 209, h: 52 });
        assert_eq!(p.baseline_y, 236);
        assert_eq!(p.text_origin, (0.0, 4.5));
        assert_eq!(p.panel, None);
    }

    #[test]
    fn baseline_centres_the_font_line_in_a_browser_line_box_and_keeps_top_plus_ascent_otherwise() {
        // Edge, Segoe UI 11.5 pt at 216 dpi: caret 43 px high, GDI line 45.89 px, ascent 37.23 px.
        let font = FontLine { ascent: 37.23, line: 45.89, cap: 0.0 };
        assert_eq!(baseline(Rect { x: 405, y: 434, w: 1, h: 43 }, font), 470);
        // EDIT: the caret box is the GDI line (44 px) or shorter (33 px) with the same top.
        assert_eq!(baseline(Rect { x: 0, y: 200, w: 0, h: 44 }, SEGOE_216), 236);
        assert_eq!(baseline(Rect { x: 0, y: 200, w: 0, h: 33 }, SEGOE_216), 236);
        // A caret taller than the line by more than 15 % (a tall line height) also keeps top plus ascent.
        assert_eq!(baseline(Rect { x: 0, y: 200, w: 0, h: 60 }, SEGOE_216), 236);
        // Inside the tolerance and taller: half the extra height goes above the text.
        assert_eq!(baseline(Rect { x: 0, y: 200, w: 0, h: 50 }, SEGOE_216), 239);
    }

    #[test]
    fn inline_window_is_the_text_width_plus_its_margin_no_invisible_rest() {
        let caret = Rect { x: 0, y: 0, w: 0, h: 44 };
        let w = |width: f32| inline(caret, 33.0, SEGOE_216, TextBox { width, ..ONE_LINE }, &LOOK).window.w;
        assert_eq!(w(10.0), 18);
        assert_eq!(w(46.0), 54);
        assert_eq!(w(46.5), 55);
        assert_eq!(w(0.0), 8);
    }

    #[test]
    fn inline_on_a_negative_second_monitor_at_96_dpi() {
        let caret = Rect { x: -1500, y: -300, w: 1, h: 20 };
        let font = FontLine { ascent: 16.0, line: 20.0, cap: 0.0 };
        let text = TextBox { width: 90.0, height: 20.0, baseline: 15.6, lines: 1 };
        let p = inline(caret, pt_to_px(11.0, 96), font, text, &LOOK);
        assert_eq!(p.window, Rect { x: -1500, y: -302, w: 94, h: 24 });
        assert_eq!(p.baseline_y, -284);
    }

    #[test]
    fn a_typed_space_teaches_the_fields_space_advance_for_its_row_and_size() {
        let caret = |x| Some(Rect { x, y: 1651, w: 1, h: 40 });
        let mut spaces = SpaceAdvance::default();
        assert_eq!(spaces.observe(7, caret(1600), Some("Second one \u{2014}")), None);
        assert_eq!(spaces.observe(7, caret(1611), Some("Second one \u{2014} ")), Some(11.0), "the caret moved 11 px for one space");
        assert_eq!(spaces.observe(7, caret(1611), Some("Second one \u{2014} ")), Some(11.0), "a redraw learns nothing new");
        assert_eq!(spaces.observe(7, caret(1630), Some("Second one \u{2014} pr")), Some(11.0), "letters keep the advance");
        assert_eq!(spaces.observe(7, caret(1651), Some("Second one \u{2014} pr  ")), Some(10.5));
        assert_eq!(spaces.observe(7, Some(Rect { h: 30, ..caret(1700).unwrap() }), Some("x")), None, "another size");
        assert_eq!(spaces.observe(8, caret(1651), Some("Second one \u{2014} pr  ")), None, "another field");
        let mut spaces = SpaceAdvance::default();
        spaces.observe(7, caret(1600), Some("a"));
        assert_eq!(spaces.observe(7, caret(1590), Some("a ")), None, "a caret that went back is no advance");
        spaces.observe(7, caret(1600), Some("a"));
        assert_eq!(spaces.observe(7, Some(Rect { y: 1691, ..caret(1611).unwrap() }), Some("a ")), None, "a wrap is no advance");
    }

    #[test]
    fn a_panel_is_clear_of_the_field_only_without_a_shared_pixel() {
        // Claude's composer in a geometry log: the panel window ends 2 px above the field.
        let field = Rect { x: 1817, y: 1624, w: 1324, h: 44 };
        assert!(clear_of_field(Rect { x: 1828, y: 1568, w: 163, h: 56 }, field));
        assert!(!clear_of_field(Rect { x: 1828, y: 1568, w: 163, h: 57 }, field), "one shared row covers the field");
        assert!(!clear_of_field(Rect { x: 1828, y: 1630, w: 163, h: 30 }, field), "a panel inside a tall field");
        assert!(clear_of_field(Rect { x: 3141, y: 1630, w: 50, h: 30 }, field));
        assert!(clear_of_field(Rect { x: 1828, y: 1668, w: 163, h: 30 }, field), "below the field");
    }

    #[test]
    fn a_panel_above_the_caret_row_inside_a_tall_field_is_input_safe() {
        // Claude's multi-line composer in a geometry log: the panel stands inside the field, its
        // body ends 6 px above the caret's row; its shadow reaches 3 px into that row's box.
        let field = Rect { x: 1002, y: 1468, w: 1318, h: 88 };
        let caret = Some(Rect { x: 2149, y: 1514, w: 1, h: 40 });
        let line = Some(Rect { x: 1002, y: 1514, w: 1148, h: 40 });
        let placed = |panel: Rect, below: bool| Placed {
            window: Rect { x: panel.x - 7, y: panel.y - 7, w: panel.w + 14, h: panel.h + 16 },
            panel: Some(panel),
            border: 1,
            shadow: (7, 2),
            text_origin: (0.0, 0.0),
            baseline_y: 0,
            below,
        };
        let above = placed(Rect { x: 1963, y: 1454, w: 357, h: 54 }, false);
        assert!(!clear_of_field(above.window, field), "the field check alone would hide it on every letter");
        assert!(panel_input_safe(&above, field, caret, line));
        assert!(!panel_input_safe(&above, field, caret, None), "no text before the caret: the row is unproven");
        assert!(!panel_input_safe(&above, field, None, line), "no caret");
        let elsewhere = Some(Rect { y: 1474, ..caret.unwrap() });
        assert!(!panel_input_safe(&above, field, elsewhere, line), "the caret is not on the text's row");
        let touching = placed(Rect { x: 1963, y: 1461, w: 357, h: 54 }, false);
        assert!(!panel_input_safe(&touching, field, caret, line), "one shared row with the typed row");
        let below = placed(Rect { x: 1963, y: 1560, w: 357, h: 54 }, true);
        assert!(!panel_input_safe(&below, Rect { h: 200, ..field }, caret, line), "a wrap lands under a panel below");
        let outside = placed(Rect { x: 1963, y: 1300, w: 357, h: 54 }, false);
        assert!(panel_input_safe(&outside, field, caret, None), "clear of the field stays safe");
    }

    #[test]
    fn mirror_sits_above_the_caret_line_left_edge_at_the_caret_5_px_gap_at_225_percent() {
        let field = Rect { x: 100, y: 300, w: 600, h: 50 };
        let caret = Rect { x: 361, y: 310, w: 0, h: 44 };
        let p = mirror(Some(caret), field, SCREEN, 33.0, 216, SEGOE_216, ONE_LINE, &LOOK);
        assert_eq!(p.panel, Some(Rect { x: 361, y: 247, w: 165, h: 58 }));
        assert_eq!(bottom(p.panel.unwrap()) + 5, caret.y);
        assert_eq!(p.border, 2);
        assert_eq!(p.shadow, (7, 2));
        assert_eq!(p.window, Rect { x: 354, y: 240, w: 179, h: 74 });
        assert_eq!(p.baseline_y, 290);
        assert_eq!(p.text_origin, (19.0, 14.5));
        assert!(!p.below);
    }

    #[test]
    fn mirror_in_a_tall_field_hangs_over_the_caret_line_not_over_the_frame() {
        // a Claude field from a geometry log: text after the caret, field
        // [1236, 1413, 1324, 433], caret on its last line at y 1803; the panel was at y 1354, 450 px above the caret
        let field = Rect { x: 1236, y: 1413, w: 1324, h: 433 };
        let caret = Rect { x: 1882, y: 1803, w: 1, h: 42 };
        let text = TextBox { width: 160.0, height: 44.0, baseline: 35.5, lines: 1 };
        let screen = Rect { x: 0, y: 0, w: 3840, h: 2160 };
        let p = mirror(Some(caret), field, screen, 33.0, 216, SEGOE_216, text, &LOOK);
        let panel = p.panel.unwrap();
        assert_eq!((panel.x, bottom(panel)), (1882, 1798));
        assert!(!p.below);
        // a caret reported outside the field (scrolled away) is held at the field's edge
        let high = Rect { y: 1200, ..caret };
        assert_eq!(bottom(mirror(Some(high), field, screen, 33.0, 216, SEGOE_216, text, &LOOK).panel.unwrap()), 1408);
    }

    #[test]
    fn mirror_moves_left_to_stay_inside_the_field() {
        let field = Rect { x: 100, y: 300, w: 600, h: 50 };
        let caret = Rect { x: 650, y: 310, w: 0, h: 44 };
        let p = mirror(Some(caret), field, SCREEN, 33.0, 216, SEGOE_216, ONE_LINE, &LOOK);
        assert_eq!(p.panel.unwrap().x, 535);
    }

    #[test]
    fn mirror_without_caret_starts_at_the_field_left_edge() {
        let field = Rect { x: 100, y: 300, w: 600, h: 50 };
        let p = mirror(None, field, SCREEN, 33.0, 216, SEGOE_216, ONE_LINE, &LOOK);
        assert_eq!(p.panel.unwrap().x, 100);
    }

    #[test]
    fn mirror_at_the_right_edge_of_the_monitor_stays_on_it() {
        let screen = Rect { x: 0, y: 0, w: 1280, h: 720 };
        let field = Rect { x: 1100, y: 100, w: 400, h: 40 };
        let caret = Rect { x: 1270, y: 105, w: 0, h: 44 };
        let p = mirror(Some(caret), field, screen, 33.0, 216, SEGOE_216, ONE_LINE, &LOOK);
        assert_eq!(p.panel.unwrap().x, 1115);
        assert_eq!(right(p.panel.unwrap()), 1280);
    }

    #[test]
    fn mirror_goes_below_the_caret_line_at_the_top_of_a_negative_monitor() {
        let screen = Rect { x: -1920, y: 0, w: 1920, h: 1080 };
        let field = Rect { x: -400, y: 10, w: 300, h: 24 };
        let caret = Rect { x: -300, y: 12, w: 1, h: 20 };
        let font = FontLine { ascent: 16.0, line: 20.0, cap: 0.0 };
        let text = TextBox { width: 90.0, height: 20.0, baseline: 15.6, lines: 1 };
        let p = mirror(Some(caret), field, screen, pt_to_px(11.0, 96), 96, font, text, &LOOK);
        // pad 5 x 3 px, gap 2, border 1, shadow 3, offset 1 at 96 dpi.
        // under the caret's line (its bottom 32), not under the field's frame (34)
        assert_eq!(p.panel, Some(Rect { x: -300, y: 34, w: 100, h: 26 }));
        assert!(p.below);
        assert_eq!(p.window, Rect { x: -303, y: 31, w: 106, h: 33 });
    }

    #[test]
    fn mirror_wraps_at_the_field_width_and_never_narrower_than_six_ems() {
        let wide = Rect { x: 100, y: 300, w: 600, h: 50 };
        assert_eq!(mirror_wrap_width(wide, SCREEN, 33.0, &LOOK), 576.0);
        let narrow = Rect { x: 100, y: 300, w: 120, h: 50 };
        assert_eq!(mirror_wrap_width(narrow, SCREEN, 33.0, &LOOK), 174.0);
        let huge = Rect { x: 0, y: 300, w: 9000, h: 50 };
        assert_eq!(mirror_wrap_width(huge, SCREEN, 33.0, &LOOK), 3020.0);
        // 144 dpi: Segoe UI 11 pt is 22 px, padding 8 px.
        assert_eq!(mirror_wrap_width(narrow, SCREEN, 22.0, &LOOK), 132.0 - 16.0);
    }

    #[test]
    fn mirror_with_three_wrapped_lines_is_as_tall_as_the_layout_and_may_leave_a_narrow_field() {
        let field = Rect { x: 100, y: 300, w: 120, h: 50 };
        let caret = Rect { x: 150, y: 305, w: 0, h: 44 };
        let text = TextBox { width: 170.0, height: 132.9, baseline: 35.5, lines: 3 };
        let p = mirror(Some(caret), field, SCREEN, 33.0, 216, SEGOE_216, text, &LOOK);
        let panel = p.panel.unwrap();
        assert_eq!((panel.w, panel.h), (194, 133 + 14));
        assert_eq!(panel.x, 26, "right edge kept at the field's right edge");
        assert_eq!(bottom(panel), 300, "5 px above the caret's line");
    }

    #[test]
    fn icon_left_of_the_field_at_its_top_at_216_dpi() {
        // 16 dip = 36 px, gap 6 dip = 14 px at 216 dpi: outside the field, not over the app's buttons inside it
        let field = Rect { x: 100, y: 300, w: 600, h: 50 };
        assert_eq!(icon(field, SCREEN, 216, &LOOK), Rect { x: 50, y: 314, w: 36, h: 36 });
    }

    #[test]
    fn icon_at_the_top_left_of_a_tall_field_at_144_dpi() {
        let field = Rect { x: 100, y: 300, w: 600, h: 400 };
        assert_eq!(icon(field, SCREEN, 144, &LOOK), Rect { x: 67, y: 309, w: 24, h: 24 });
    }

    #[test]
    fn icon_moves_right_or_inside_at_the_monitor_edge() {
        let screen = Rect { x: 0, y: 0, w: 1280, h: 720 };
        let at_left = Rect { x: 10, y: 100, w: 380, h: 40 };
        assert_eq!(icon(at_left, screen, 96, &LOOK), Rect { x: 396, y: 106, w: 16, h: 16 });
        let full_width = Rect { x: 0, y: 100, w: 1280, h: 40 };
        assert_eq!(icon(full_width, screen, 96, &LOOK), Rect { x: 6, y: 106, w: 16, h: 16 });
    }

    #[test]
    fn icon_on_a_negative_monitor_stays_above_its_bottom() {
        let screen = Rect { x: -1920, y: 0, w: 1920, h: 1080 };
        let field = Rect { x: -800, y: 1070, w: 300, h: 20 };
        assert_eq!(icon(field, screen, 96, &LOOK), Rect { x: -822, y: 1064, w: 16, h: 16 });
    }

    #[test]
    fn icon_spot_above_the_field_at_its_right_edge_at_144_dpi() {
        // 16 dip = 24 px, gap 6 dip = 9 px at 144 dpi: right edge at the field's right edge (700), bottom 9 px above its
        // top (300), never on the field's edge
        let field = Rect { x: 100, y: 300, w: 600, h: 50 };
        let spots = icon_spots(field, SCREEN, None, 144, &LOOK);
        assert_eq!(spots, [Rect { x: 676, y: 267, w: 24, h: 24 }]);
        assert_eq!(icon_clearance(spots[0], 144, &LOOK), Rect { x: 667, y: 258, w: 42, h: 33 });
        assert_eq!(bottom(spots[0]) + 9, field.y);
    }

    #[test]
    fn no_icon_where_its_clearance_leaves_the_monitor_or_the_field_is_narrower_than_it() {
        let screen = Rect { x: 0, y: 0, w: 1280, h: 720 };
        assert_eq!(icon_spots(Rect { x: 0, y: 0, w: 1280, h: 40 }, screen, None, 96, &LOOK), [], "no room above");
        assert_eq!(icon_spots(Rect { x: 0, y: 24, w: 600, h: 40 }, screen, None, 96, &LOOK), [], "the icon fits, its gap above does not");
        assert_eq!(icon_spots(Rect { x: 900, y: 100, w: 380, h: 40 }, screen, None, 96, &LOOK), [], "the gap on its right leaves the monitor");
        assert_eq!(icon_spots(Rect { x: 10, y: 100, w: 15, h: 40 }, screen, None, 96, &LOOK), [], "narrower than the icon");
        assert_eq!(
            icon_spots(Rect { x: 10, y: 100, w: 380, h: 40 }, screen, None, 96, &LOOK),
            [Rect { x: 374, y: 78, w: 16, h: 16 }]
        );
    }

    #[test]
    fn notepad_field_under_its_tabs_gets_the_place_only_if_the_tabs_leave_it_free_at_216_dpi() {
        // 16 dip = 36 px, gap 6 dip = 14 px at 216 dpi. Notepad (from a geometry log): the text starts 10 px from the
        // window's left edge and runs to 24 px from its right edge; the menu and tabs are above it.
        let window = Rect { x: 1160, y: 560, w: 1520, h: 1270 };
        let field = Rect { x: 1170, y: 764, w: 1486, h: 1046 };
        let spots = icon_spots(field, Rect { x: 0, y: 0, w: 3840, h: 2160 }, Some(window), 216, &LOOK);
        assert_eq!(spots, [Rect { x: 2620, y: 714, w: 36, h: 36 }]);
        assert_eq!(first_free_spot(&spots, |_| false), None, "the menu bar above is taken: no icon at all");
    }

    #[test]
    fn telegram_field_between_its_buttons_gets_the_place_above_its_right_end_or_none_at_216_dpi() {
        // A Telegram geometry log: field [1728, 1760, 614, 56] at 216 dpi, the paper clip left of it, the emoji button right of it.
        // Neither side is a place any more; the place above at the right end, 14 px clear of the field's top edge.
        let window = Rect { x: 1400, y: 300, w: 1100, h: 1560 };
        let field = Rect { x: 1728, y: 1760, w: 614, h: 56 };
        let spots = icon_spots(field, Rect { x: 0, y: 0, w: 3840, h: 2160 }, Some(window), 216, &LOOK);
        assert_eq!(spots, [Rect { x: 2306, y: 1710, w: 36, h: 36 }]);
        assert!(bottom(spots[0]) < field.y, "not on the field's top edge");
        assert_eq!(first_free_spot(&spots, |_| false), None, "taken: no icon, never inside the field or beside it");
        assert_eq!(first_free_spot(&spots, |_| true), Some(spots[0]));
    }

    /// The field's centre on the left monitor, the place at its right end on the right
    /// one, inside the same window: the place is on a monitor and is taken; one across the monitors' seam is not.
    #[test]
    fn a_place_on_the_other_monitor_inside_the_window_is_kept() {
        let monitors = [Rect { x: 0, y: 0, w: 1920, h: 1080 }, Rect { x: 1920, y: 0, w: 1920, h: 1080 }];
        let on = |r: Rect| monitors.iter().any(|&m| inside(r, m));
        let window = Rect { x: 1000, y: 100, w: 2000, h: 800 };
        let field = Rect { x: 1500, y: 400, w: 500, h: 40 }; // its centre on the left monitor
        let place = Rect { x: 1984, y: 378, w: 16, h: 16 }; // with its clearance wholly on the right monitor
        assert_eq!(icon_spots_on(field, on, Some(window), 96, &LOOK), [place]);
        assert_eq!(icon_spots(field, monitors[0], Some(window), 96, &LOOK), [], "by the centre's monitor alone it was dropped");
        let field = Rect { x: 1500, y: 400, w: 430, h: 40 };
        assert_eq!(icon_spots_on(field, on, Some(window), 96, &LOOK), [], "across the seam: wholly on no monitor");
    }

    #[test]
    fn a_field_reaching_past_its_window_is_clipped_to_it_first() {
        let window = Rect { x: 200, y: 100, w: 800, h: 600 };
        let scrolled = Rect { x: 300, y: 50, w: 600, h: 400 }; // its top scrolled above the window's top
        assert_eq!(icon_spots(scrolled, SCREEN, Some(window), 96, &LOOK), [], "above the visible top is outside the window");
        let wide = Rect { x: 300, y: 150, w: 900, h: 300 }; // its right part past the window's right edge
        assert_eq!(
            icon_spots(wide, SCREEN, Some(window), 96, &LOOK),
            [],
            "clipped at 1000, the gap right of the icon leaves the window"
        );
        let field = Rect { x: 300, y: 150, w: 600, h: 300 };
        assert_eq!(icon_spots(field, SCREEN, Some(window), 96, &LOOK), [Rect { x: 884, y: 128, w: 16, h: 16 }]);
        let outside = Rect { x: 1100, y: 100, w: 200, h: 40 };
        assert_eq!(icon_spots(outside, SCREEN, Some(window), 96, &LOOK), []);
    }

    #[test]
    fn a_field_told_1_or_2_px_apart_is_the_same_field_for_the_icon() {
        let field = Rect { x: 1575, y: 1834, w: 1324, h: 44 };
        assert!(same_icon_field(field, Rect { x: 1576, y: 1832, w: 1324, h: 46 }));
        assert!(same_icon_field(field, Rect { x: 1573, y: 1836, w: 1325, h: 42 }));
        assert!(!same_icon_field(field, Rect { x: 1575, y: 1831, w: 1324, h: 47 }), "3 px: moved");
        // Claude's composer grown to a second line: its top moved up, a new place
        assert!(!same_icon_field(field, Rect { x: 1575, y: 1791, w: 1324, h: 87 }));
    }

    #[test]
    fn first_free_spot_takes_the_first_free_place_else_none() {
        let spots = [
            Rect { x: 1, y: 0, w: 16, h: 16 },
            Rect { x: 2, y: 0, w: 16, h: 16 },
            Rect { x: 3, y: 0, w: 16, h: 16 },
        ];
        assert_eq!(first_free_spot(&spots, |_| true).map(|r| r.x), Some(1));
        assert_eq!(first_free_spot(&spots, |r| r.x != 1).map(|r| r.x), Some(2));
        assert_eq!(first_free_spot(&spots, |r| r.x == 3).map(|r| r.x), Some(3));
        let mut asked = Vec::new();
        assert_eq!(first_free_spot(&spots, |r| { asked.push(r.x); false }), None);
        assert_eq!(asked, [1, 2, 3]);
        assert_eq!(first_free_spot(&[], |_| true), None);
    }

    const ITEMS_96: [ListItemSize; 3] =
        [ListItemSize { lead: 7.0, main: 40.2, narrow: false }, ListItemSize { lead: 7.0, main: 55.7, narrow: false }, ListItemSize { lead: 7.0, main: 31.0, narrow: false }];
    /// Segoe UI 9 pt at 96 dpi (12 px), line metrics rounded.
    const LIST_96: FontLine = FontLine { ascent: 13.0, line: 16.0, cap: 0.0 };

    #[test]
    fn list_hangs_under_the_caret_at_96_dpi() {
        let caret = Rect { x: 500, y: 300, w: 1, h: 20 };
        let p = list(caret, Rect { x: 0, y: 0, w: 1920, h: 1080 }, 12.0, 96, LIST_96, &ITEMS_96, &LOOK);
        // pad 3, item pad 6 x 2, gap 7, columns 7 + 56: 88 wide; items 16 + 2 x 2 = 20 high, 3 of them + 2 x 3.
        assert_eq!(p.panel, Rect { x: 500, y: 324, w: 88, h: 66 });
        assert_eq!(p.window, Rect { x: 497, y: 321, w: 94, h: 73 });
        assert_eq!((p.border, p.shadow, p.above), (1, (3, 1), false));
        assert_eq!(p.items, vec![
            Rect { x: 6, y: 6, w: 82, h: 20 },
            Rect { x: 6, y: 26, w: 82, h: 20 },
            Rect { x: 6, y: 46, w: 82, h: 20 },
        ]);
        assert_eq!((p.lead_x, p.main_x, p.baseline), (12.0, 26.0, 15.0));
    }

    #[test]
    fn list_goes_above_the_caret_at_the_bottom_of_the_monitor() {
        let caret = Rect { x: 500, y: 1040, w: 1, h: 20 };
        let p = list(caret, Rect { x: 0, y: 0, w: 1920, h: 1080 }, 12.0, 96, LIST_96, &ITEMS_96, &LOOK);
        assert_eq!(p.panel, Rect { x: 500, y: 970, w: 88, h: 66 });
        assert!(p.above);
    }

    #[test]
    fn list_stays_on_a_second_monitor_with_negative_coordinates() {
        let screen = Rect { x: -1920, y: -200, w: 1920, h: 1080 };
        // at the monitor's right edge: moved left so that it ends at x = 0
        let p = list(Rect { x: -60, y: 400, w: 1, h: 20 }, screen, 12.0, 96, LIST_96, &ITEMS_96, &LOOK);
        assert_eq!(p.panel, Rect { x: -88, y: 424, w: 88, h: 66 });
        // a selection at the top-left corner: below it, at the monitor's left edge
        let p = list(Rect { x: -1925, y: -200, w: 80, h: 20 }, screen, 12.0, 96, LIST_96, &ITEMS_96, &LOOK);
        assert_eq!(p.panel, Rect { x: -1920, y: -176, w: 88, h: 66 });
        assert!(!p.above);
    }

    /// The strip at 96 dpi: places «1» + mark 12 px, «2 встреча» and «3» + emoji. The mark's place as
    /// wide as its own content, 2 × 6 + 7 + 4 + 12 = 35 px; each word place as wide as the widest word place,
    /// 2 × 6 + 7 + 4 + 56 = 79 px; with 2 × 3 padding 199 px; one item 20 px high.
    #[test]
    fn strip_lays_the_places_in_one_row_the_mark_narrow_the_words_equal_with_lines_between() {
        let caret = Rect { x: 500, y: 300, w: 1, h: 20 };
        let items = [
            ListItemSize { lead: 6.2, main: 12.0, narrow: true },
            ListItemSize { lead: 6.4, main: 55.7, narrow: false },
            ListItemSize { lead: 6.4, main: 16.0, narrow: false },
        ];
        let screen = Rect { x: 0, y: 0, w: 1920, h: 1080 };
        let p = strip(caret, None, screen, 12.0, 96, LIST_96, &items, &LOOK);
        assert_eq!(p.panel, Rect { x: 500, y: 324, w: 199, h: 26 });
        assert_eq!(p.window, Rect { x: 497, y: 321, w: 205, h: 33 });
        assert_eq!(p.items, vec![
            Rect { x: 6, y: 6, w: 35, h: 20 },
            Rect { x: 41, y: 6, w: 79, h: 20 },
            Rect { x: 120, y: 6, w: 79, h: 20 },
        ]);
        assert_eq!(p.separators, vec![41.0, 120.0]);
        // number and content one group centred: 7 + 4 + 12 = 23 in 35 → 6 from the place's edge; 7 + 4 + 56 = 67 in 79 → 6;
        // 7 + 4 + 16 = 27 → 26
        assert_eq!(p.columns, vec![(12.0, 23.0), (47.0, 58.0), (146.0, 157.0)]);
        for ((c, (lead_x, _)), i) in p.items.iter().zip(&p.columns).zip(&items) {
            let w = 7 + 4 + i.main.ceil() as i32;
            let (l, r) = (*lead_x as i32 - c.x, c.x + c.w - (*lead_x as i32 + w));
            assert!((l - r).abs() <= 1, "group off centre: {l} left, {r} right");
        }
        assert_eq!(p.above, false);
        // at the bottom of the monitor it goes above the caret, as the list
        let low = strip(Rect { x: 500, y: 1050, w: 1, h: 20 }, None, screen, 12.0, 96, LIST_96, &items, &LOOK);
        assert_eq!((low.panel.y, low.above), (1050 - 4 - 26, true));
        // without numbers the content alone is centred
        let bare = strip(caret, None, screen, 12.0, 96, LIST_96, &[ListItemSize { lead: 0.0, main: 40.0, narrow: false }], &LOOK);
        assert_eq!((bare.items[0].w, bare.columns[0]), (52, (12.0, 12.0)));
    }

    /// «2 Нужно» sat low in its place: the baseline under the whole ascent (13 of 16 px, room
    /// for accents above the capitals) put the capitals 2 px low; now the capitals (cap 8.4 px) are in the middle of
    /// the 20 px place: baseline (20 + 8.4) / 2 = 14, capitals from 5.6 to 14, 6 px above and below.
    #[test]
    fn strip_centres_the_capitals_of_its_text_up_and_down() {
        let items = [ListItemSize { lead: 6.0, main: 40.0, narrow: false }];
        let font = FontLine { ascent: 13.0, line: 16.0, cap: 8.4 };
        let p = strip(Rect { x: 500, y: 300, w: 1, h: 20 }, None, Rect { x: 0, y: 0, w: 1920, h: 1080 }, 12.0, 96, font, &items, &LOOK);
        assert_eq!(p.baseline, 14.0);
        let (above, below) = (p.baseline - font.cap, p.items[0].h as f32 - p.baseline);
        assert!((above - below).abs() <= 1.0, "{above} above the capitals, {below} below");
        // Segoe UI at 225 % (27 px): ascent 29, line 36, capitals 18.9: baseline 27 of a 40 px place, not 31
        let font = FontLine { ascent: 29.0, line: 36.0, cap: 18.9 };
        let p = strip(Rect { x: 500, y: 300, w: 1, h: 20 }, None, Rect { x: 0, y: 0, w: 3840, h: 2160 }, 27.0, 216, font, &items, &LOOK);
        assert_eq!((p.items[0].h, p.baseline), (36 + 2 * em(27.0, LOOK.list_item_pad_y_em).round() as i32, ((p.items[0].h as f32 + 18.9) / 2.0).round()));
    }

    /// The strip stays where it was dragged, wherever the caret is, and does not leave the monitor.
    #[test]
    fn strip_pinned_stays_at_its_point_and_on_its_monitor() {
        let items = [ListItemSize { lead: 6.0, main: 40.0, narrow: false }; 3];
        let screen = Rect { x: 0, y: 0, w: 1920, h: 1080 };
        let caret = Rect { x: 500, y: 1050, w: 1, h: 20 };
        let p = strip(caret, Some((100, 200)), screen, 12.0, 96, LIST_96, &items, &LOOK);
        assert_eq!((p.panel.x, p.panel.y, p.above), (100, 200, false), "the caret does not move it");
        let w = p.panel.w;
        // past the right and the bottom edge: moved back onto the monitor, shadow included
        let p = strip(caret, Some((1900, 1075)), screen, 12.0, 96, LIST_96, &items, &LOOK);
        assert_eq!((p.panel.x, p.panel.y), (1920 - w, 1080 - 26 - 3 - 1));
        // a second monitor on the left
        let left = Rect { x: -1920, y: 0, w: 1920, h: 1080 };
        let p = strip(caret, Some((-2000, -50)), left, 12.0, 96, LIST_96, &items, &LOOK);
        assert_eq!((p.panel.x, p.panel.y), (-1920, 0));
    }

    /// A saved point on no monitor (unplugged, resolution changed): the strip hangs at the caret, the point is kept.
    #[test]
    fn strip_monitor_is_the_one_holding_the_saved_point_or_none() {
        let monitors = [Rect { x: 0, y: 0, w: 1920, h: 1080 }, Rect { x: 1920, y: 0, w: 2560, h: 1440 }];
        let at = |x: i32, y: i32| monitors.iter().copied().find(|m| x >= m.x && x < right(*m) && y >= m.y && y < bottom(*m));
        assert_eq!(strip_monitor(None, at), None);
        assert_eq!(strip_monitor(Some((100, 100)), at), Some(((100, 100), monitors[0])));
        assert_eq!(strip_monitor(Some((3000, 1200)), at), Some(((3000, 1200), monitors[1])));
        assert_eq!(strip_monitor(Some((3000, 1500)), at), None, "below the second monitor: at the caret");
        assert_eq!(strip_monitor(Some((-10, 5)), at), None);
    }

    /// A line at the edge of the marked place stuck to its background («|2 встреча»).
    #[test]
    fn strip_hides_the_lines_at_the_edges_of_the_marked_place() {
        let items = [ListItemSize { lead: 6.0, main: 12.0, narrow: false }; 5];
        let p = strip(Rect { x: 500, y: 300, w: 1, h: 20 }, None, Rect { x: 0, y: 0, w: 1920, h: 1080 }, 12.0, 96, LIST_96, &items, &LOOK);
        let x = p.separators.clone();
        assert_eq!(x.len(), 4);
        assert_eq!(strip_separators(&p, None), x);
        assert_eq!(strip_separators(&p, Some(2)), vec![x[0], x[3]]);
        assert_eq!(strip_separators(&p, Some(0)), vec![x[1], x[2], x[3]]);
        assert_eq!(strip_separators(&p, Some(4)), vec![x[0], x[1], x[2]]);
    }

    #[test]
    fn list_scales_with_dpi_144_and_216() {
        let screen = Rect { x: 0, y: 0, w: 3044, h: 1641 };
        let caret = Rect { x: 412, y: 300, w: 2, h: 44 };
        // 144 dpi, 18 px: pad 5, item pad 9 x 4, gap 11; 18 + 10 + 11 + 20 = 59 + 10 = 69, the minimum 4 em is 72.
        let p = list(caret, screen, 18.0, 144, FontLine { ascent: 20.0, line: 24.0, cap: 0.0 }, &[ListItemSize { lead: 10.0, main: 20.0, narrow: false }], &LOOK);
        assert_eq!(p.panel, Rect { x: 412, y: 350, w: 72, h: 42 });
        assert_eq!((p.border, p.shadow), (2, (5, 2)));
        assert_eq!(p.items, vec![Rect { x: 10, y: 10, w: 62, h: 32 }]);
        assert_eq!((p.lead_x, p.main_x, p.baseline), (19.0, 40.0, 24.0));
        // 216 dpi, 27 px: pad 7, item pad 14 x 5, gap 16, below the caret by 9 px; 28 + 16 + 16 + 121 + 14 = 195.
        let p = list(caret, screen, 27.0, 216, FontLine { ascent: 29.0, line: 36.0, cap: 0.0 }, &[ListItemSize { lead: 16.0, main: 120.3, narrow: false }], &LOOK);
        assert_eq!(p.panel, Rect { x: 412, y: 353, w: 195, h: 60 });
        assert_eq!(p.window, Rect { x: 405, y: 346, w: 209, h: 76 });
        assert_eq!((p.border, p.shadow), (2, (7, 2)));
        assert_eq!((p.lead_x, p.main_x, p.baseline), (28.0, 60.0, 34.0));
    }
    #[test]
    fn size_follows_the_caret_of_a_zoomed_page() {
        // A test page at 216 dpi: 12 pt Segoe UI is 36 px with a 48 px line (GDI ascent + descent).
        assert_eq!(calibrated_size(36.0, 48.0, 48), 36.0, "no zoom");
        assert_eq!(calibrated_size(36.0, 48.0, 47), 36.0, "1 px of rounding");
        assert_eq!(calibrated_size(36.0, 48.0, 43), 32.25, "CSS zoom 0.875: caret 43 px");
        assert_eq!(calibrated_size(36.0, 48.0, 44), 33.0, "browser zoom 90 %: caret 44 px");
        assert_eq!(calibrated_size(36.0, 48.0, 54), 40.5, "zoom 112.5 %");
        assert_eq!(calibrated_size(33.0, 44.0, 33), 33.0, "EDIT reports the em as its caret");
        assert_eq!(calibrated_size(36.0, 48.0, 64), 36.0, "beyond the ceiling");
        assert_eq!(calibrated_size(36.0, 0.0, 43), 36.0);
        assert_eq!(calibrated_size(36.0, 48.0, 0), 36.0);
    }

    /// Every character 10 px wide: widths are exact and the expected lines can be counted by hand.
    fn tens(s: &str) -> f32 {
        s.chars().count() as f32 * 10.0
    }

    #[test]
    fn long_hint_wraps_after_spaces_first_line_after_the_caret() {
        assert_eq!(wrap_words(" one two three", 100.0, 300.0, tens), vec![" one two ", "three"]);
        assert_eq!(wrap_words(" one two three", 200.0, 300.0, tens), vec![" one two three"]);
        assert_eq!(wrap_words(" aa bb cc dd ee", 50.0, 60.0, tens), vec![" aa ", "bb cc ", "dd ee"]);
        // Not even the first word fits after the caret: the first line keeps only the leading space.
        assert_eq!(wrap_words(" longword x", 30.0, 200.0, tens), vec![" ", "longword x"]);
        // A word wider than a whole line stays whole on its own line.
        assert_eq!(wrap_words(" a verylongword b", 30.0, 50.0, tens), vec![" a ", "verylongword ", "b"]);
        assert_eq!(wrap_words("", 30.0, 50.0, tens), vec![""]);
    }

    #[test]
    fn wrapped_hint_window_covers_the_drawn_lines_and_stops_100_pt_below_the_caret() {
        // A textarea at 216 dpi: field 248..1688, caret at 654 (2 px wide), 48 px font line, text from 272.
        let caret = Rect { x: 654, y: 446, w: 2, h: 48 };
        let frame = Rect { x: 248, y: 423, w: 1440, h: 383 };
        let font = FontLine { ascent: 38.8, line: 48.0, cap: 0.0 };
        let first = TextBox { width: 1000.0, height: 48.0, baseline: 38.5, lines: 1 };
        let next = TextBox { width: 1300.0, ..first };
        let (head, tail) = wrap_indents(frame.x, Some(272), 216);
        assert_eq!((head, tail), (24, 24));
        let fx = first_indent(caret, frame.x, 216);
        assert_eq!(fx, 408);
        // Five lines: baseline 485, margin 4 px; down to the fifth line's descent (485 + 4 x 54 + 10 + 4 = 715), from
        // the next lines' indent (24 - 4) to the first line's end (408 + 1000 + 4).
        let (p, origins) = inline_wrapped(caret, frame, fx, head, 54, 36.0, 216, font, &[first, next, next, next, next], &LOOK);
        assert_eq!(p.window, Rect { x: 268, y: 442, w: 1392, h: 273 });
        assert_eq!(origins, vec![(388.0, 4.5), (4.0, 58.5), (4.0, 112.5), (4.0, 166.5), (4.0, 220.5)]);
        assert_eq!(p.text_origin, origins[0]);
        // One line: only that line, from the caret.
        let (p1, o1) = inline_wrapped(caret, frame, fx, head, 54, 36.0, 216, font, &[first], &LOOK);
        assert_eq!(p1.window, Rect { x: 652, y: 442, w: 1008, h: 57 });
        assert_eq!(o1, vec![(4.0, 4.5)]);
        // Eight lines reach past the caret's bottom plus 100 pt (300 px): the window stops there, lower lines are cut.
        let (p8, _) = inline_wrapped(caret, frame, fx, head, 54, 36.0, 216, font, &[first, next, next, next, next, next, next, next], &LOOK);
        assert_eq!(bottom(p8.window), 446 + 48 + 300);
        // A word wider than the field: the window ends at the field's right edge.
        let wide = TextBox { width: 3000.0, ..first };
        let (pw, _) = inline_wrapped(caret, frame, fx, head, 54, 36.0, 216, font, &[first, wide], &LOOK);
        assert_eq!(right(pw.window), right(frame));
    }

    #[test]
    fn wrapped_backdrop_covers_each_line_without_covering_the_typed_prefix() {
        for dpi in [96, 216] {
            let scale = dpi as f32 / 96.0;
            let px = |v: f32| (v * scale).round() as i32;
            let caret = Rect { x: px(160.0), y: px(100.0), w: px(1.0), h: px(20.0) };
            let frame = Rect { x: px(40.0), y: px(80.0), w: px(400.0), h: px(250.0) };
            let font = FontLine { ascent: 16.0 * scale, line: 20.0 * scale, cap: 0.0 };
            let text = TextBox { width: 80.0 * scale, height: font.line, baseline: font.ascent, lines: 1 };
            let boxes = [text, TextBox { width: 240.0 * scale, ..text }, TextBox { width: 50.0 * scale, ..text }];
            let head = px(10.0);
            let (p, origins) = inline_wrapped(caret, frame, first_indent(caret, frame.x, dpi), head,
                px(24.0), 16.0 * scale, dpi, font, &boxes, &LOOK);
            let fragments = inline_fragments(p.window, origins.iter().copied().zip(boxes));
            assert_eq!(fragments.len(), 3);
            let screen: Vec<_> = fragments.iter().map(|f| f.on_screen(p.window)).collect();
            assert_eq!(screen[0].x, right(caret));
            assert_eq!(screen[1].x, frame.x + head);
            assert_eq!(screen[2].x, frame.x + head);
            assert_eq!(screen[2].w, (50.0 * scale).ceil() as i32);
            // A full enclosing rectangle would cover both these points. Separate fragments leave them clear.
            let covered = |x, y| screen.iter().any(|r| x >= r.x && x < right(*r) && y >= r.y && y < bottom(*r));
            assert!(!covered(caret.x - px(5.0), caret.y + px(10.0)), "typed prefix at {dpi} DPI");
            assert!(!covered(frame.x + px(150.0), screen[2].y + px(10.0)), "short last line at {dpi} DPI");
            assert_eq!(screen[1].y - screen[0].y, px(24.0));
            assert_eq!(screen[1].w, px(240.0));
            assert_eq!(screen[2].h, px(20.0));
        }
    }

    #[test]
    fn inline_backdrop_omits_empty_lines_and_clips_to_the_picture() {
        let window = Rect { x: -500, y: 200, w: 200, h: 65 };
        let text = TextBox { width: 300.0, height: 20.0, baseline: 16.0, lines: 1 };
        let fragments = inline_fragments(window, [
            ((150.0, 0.0), TextBox { width: 0.0, ..text }), // first word did not fit after the caret
            ((10.0, 24.5), text), // overlong word clips at the field edge
            ((10.0, 48.5), TextBox { width: 50.0, ..text }), // wrap-height limit clips the last line
            ((10.0, 72.5), text), // entirely below that limit
        ]);
        assert_eq!(fragments, [
            Fragment { x: 10.0, y: 24.5, w: 190.0, h: 20.0 },
            Fragment { x: 10.0, y: 48.5, w: 50.0, h: 16.5 },
        ]);
        assert_eq!(fragments[0].on_screen(window), Rect { x: -490, y: 224, w: 190, h: 21 });
        assert_eq!(bottom(fragments[1].on_screen(window)), bottom(window));
        assert!(fragments.iter().all(|f| f.y >= 24.5), "the empty caret line stays completely clear");
    }

    #[test]
    fn fade_slows_down_towards_the_end_and_a_reversed_fade_keeps_the_speed() {
        let fade_in = Fade::towards(0.0, 1.0, 0.12);
        assert_eq!(fade_in.secs, 0.12);
        assert_eq!(fade_in.at(0.0), 0.0);
        assert!((fade_in.at(0.06) - 0.75).abs() < 1e-6, "half the time: three quarters of the way");
        assert_eq!(fade_in.at(0.12), 1.0);
        assert_eq!(fade_in.at(5.0), 1.0);
        // the cubic DirectComposition runs is the same curve
        let (c0, c1, c2, c3) = fade_in.cubic();
        let t = 0.03_f32;
        assert!((c0 + c1 * t + c2 * t * t + c3 * t * t * t - fade_in.at(t)).abs() < 1e-5);
        // a fade-out stopped at 0.4 and turned back in takes 0.6 of the fade-in time
        let back = Fade::towards(0.4, 1.0, 0.12);
        assert!((back.secs - 0.072).abs() < 1e-6);
        assert_eq!(back.at(0.0), 0.4);
        let out = Fade::towards(1.0, 0.0, 0.25);
        assert_eq!(out.secs, 0.25);
        assert!((out.at(0.125) - 0.25).abs() < 1e-6);
        assert_eq!(Fade::towards(1.0, 1.0, 0.12).at(0.0), 1.0, "nothing to fade");
    }

    #[test]
    fn wrapped_lines_stop_at_the_fields_bottom_edge() {
        // caret 446..494, font line 48 with ascent 38.8: baseline 485, the first line's descent ends at 495
        let caret = Rect { x: 654, y: 446, w: 2, h: 48 };
        let font = FontLine { ascent: 38.8, line: 48.0, cap: 0.0 };
        assert_eq!(lines_within(caret, font, 54, 806, 5), 5, "a tall field holds them all");
        assert_eq!(lines_within(caret, font, 54, 549, 5), 2, "495 and 549 fit, 603 does not");
        assert_eq!(lines_within(caret, font, 54, 548, 5), 1);
        assert_eq!(lines_within(caret, font, 54, 495, 5), 1, "the first line exactly at the edge");
        assert_eq!(lines_within(caret, font, 54, 494, 5), 0, "not even the first line: the panel");
    }

    #[test]
    fn wrapped_hint_stops_above_the_fields_next_text() {
        // a Claude field from a geometry log: caret [2503,1281,1,42] at the end of
        // a paragraph, field [1425,1237,1146,346], line step 44, Segoe UI 11.5 pt at 216 dpi; the next paragraph
        // («У других»…) starts on the next line, and the hint was drawn wrapped over it
        let caret = Rect { x: 2503, y: 1281, w: 1, h: 42 };
        let font = FontLine { ascent: 37.2, line: 45.9, cap: 0.0 };
        let lines = vec!["сен, ".to_owned(), "я бы хотел, чтобы ".to_owned(), "ты перечислил".to_owned()];
        let within = lines_within(caret, font, 44, 1237 + 346, lines.len());
        assert_eq!(within, 3, "the field's bottom edge alone lets all three lines in");
        assert_eq!(wrapped_lines_shown(&lines, within, None), 3, "no text below: as before");
        assert_eq!(wrapped_lines_shown(&lines, within, Some(0)), 1, "text on the next line: only the caret's line");
        assert_eq!(wrapped_lines_shown(&lines, within, Some(1)), 2, "one blank line below: one more line");
        assert_eq!(wrapped_lines_shown(&lines, 1, Some(5)), 1, "the field's bottom edge still counts");
        let late = vec![String::new(), "согласен, ".to_owned()];
        assert_eq!(wrapped_lines_shown(&late, 2, Some(0)), 0, "not even the first word on the caret's line: the panel");
        assert_eq!(wrapped_lines_shown(&late, 1, None), 0, "the same at the field's bottom edge");
        assert_eq!(wrapped_lines_shown(&late, 2, None), 2, "a free line below takes the word");
        assert_eq!(wrapped_lines_shown(&lines, 0, None), 0, "not even the first line fits: the panel");
    }

    #[test]
    fn indents_of_the_next_lines_as_in_the_original() {
        // 50 pt = 150 px and 30 pt = 90 px at 216 dpi.
        assert_eq!(wrap_indents(100, None, 216), (0, 0), "no text rectangle: from the frame");
        assert_eq!(wrap_indents(100, Some(100), 216), (0, 0), "0 is not above 0");
        assert_eq!(wrap_indents(100, Some(90), 216), (0, 0), "text left of the frame");
        assert_eq!(wrap_indents(100, Some(189), 216), (89, 89), "below 30 pt: both sides");
        assert_eq!(wrap_indents(100, Some(190), 216), (90, 0), "30 pt: left only");
        assert_eq!(wrap_indents(100, Some(249), 216), (149, 0));
        assert_eq!(wrap_indents(100, Some(250), 216), (0, 0), "50 pt: from the frame");
        assert_eq!(wrap_indents(100, Some(120), 96), (20, 20), "at 96 dpi 30 pt = 40 px");
        assert_eq!(wrap_indents(100, Some(167), 96), (0, 0), "at 96 dpi 50 pt = 66.7 px");
    }

    #[test]
    fn first_line_starts_after_the_caret_plus_1_pt_for_a_zero_width_caret() {
        assert_eq!(first_indent(Rect { x: 654, y: 0, w: 2, h: 48 }, 248, 216), 408);
        assert_eq!(first_indent(Rect { x: 654, y: 0, w: 0, h: 48 }, 248, 216), 409, "1 pt = 3 px at 216 dpi");
        assert_eq!(first_indent(Rect { x: 654, y: 0, w: 0, h: 48 }, 248, 96), 407, "1 pt = 1.33 px at 96 dpi");
    }

    #[test]
    fn single_line_below_two_line_heights() {
        assert!(is_single_line(95, 48.0));
        assert!(!is_single_line(96, 48.0));
        assert!(!is_single_line(383, 48.0));
        assert!(is_single_line(70, 48.0), "a chat input one line high with padding");
    }

    #[test]
    fn composition_host_keeps_application_bounds_while_typing() {
        let app = Rect { x: -1200, y: 90, w: 1000, h: 700 };
        for hint in [
            Rect { x: -900, y: 500, w: 300, h: 40 },
            Rect { x: -850, y: 499, w: 400, h: 41 },
        ] {
            assert_eq!(composition_host(Some(app), hint), app);
        }
        let outside = Rect { x: -1190, y: 60, w: 1100, h: 50 };
        // The union with the application's frame made Snipping Tool's Window mode take
        // the application down to a strip below it. A picture sticking out keeps only its own rows.
        assert_eq!(composition_host(Some(app), outside), Rect { x: -1200, y: 60, w: 1110, h: 50 });
        assert_eq!(composition_host(None, outside), outside);
        assert_eq!(composition_host(Some(Rect { w: 0, ..app }), outside), outside);
    }

    #[test]
    fn a_picture_outside_the_application_never_widens_its_frame_for_window_capture() {
        // Claude's window and the strip dragged below its bottom edge.
        let app = Rect { x: 0, y: 0, w: 2000, h: 1085 };
        let strip = Rect { x: 830, y: 1195, w: 186, h: 44 };
        let host = composition_host(Some(app), strip);
        assert_eq!(host, Rect { x: 0, y: 1195, w: 2000, h: 44 });
        assert!(clear_of_field(host, app), "the host shares no pixel with the application: its frame stays its own");
        let moved = Rect { x: 1100, ..strip };
        assert_eq!(composition_host(Some(app), moved), host, "a move along its rows keeps the same host");
        let straddling = Rect { y: 1060, ..strip };
        let host = composition_host(Some(app), straddling);
        assert_eq!((host.y, host.h, host.x, host.w), (1060, 44, 0, 2000));
    }

    #[test]
    fn size_fitted_to_the_fields_own_text() {
        // CSS zoom 0.875 at 216 dpi: 12 pt reported (36 px); "Это длинная подсказка" is 382 px at 36 px, 334 px on screen.
        assert_eq!(size_from_text(36.0, 382.0, 334, 21), Some(36.0 * 334.0 / 382.0));
        assert_eq!(size_from_text(36.0, 140.0, 140, 7), Some(36.0));
        assert_eq!(size_from_text(36.0, 40.0, 35, 3), None, "three characters: noisy");
        assert_eq!(size_from_text(36.0, 100.0, 107, 4), None, "narrower than 3 em (108 px)");
        assert_eq!(size_from_text(36.0, 110.0, 108, 4), Some(36.0 * 108.0 / 110.0));
        assert_eq!(size_from_text(36.0, 0.0, 200, 10), None);
    }

}

#[cfg(test)]
mod text_width_transform_tests {
    use super::*;
    fn point(m:[f32;6],x:f32,y:f32)->(f32,f32){(x*m[0]+y*m[2]+m[4],x*m[1]+y*m[3]+m[5])}
    #[test]
    fn scaling_keeps_text_origin_and_atlas_translation_in_physical_coordinates() {
        for base in [[1.,0.,0.,1.,9.,7.],[0.,1.,-1.,0.,10.,20.]] {
            let scaled=text_width_transform(base,11.,0.5);
            assert_eq!(point(scaled,11.,13.),point(base,11.,13.));
            assert_eq!(point(scaled,31.,13.),point(base,21.,13.));
            assert_eq!(text_width_transform(base,11.,1.),base);
        }
    }
}
