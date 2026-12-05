//! The line's baseline from the screen's pixels: a strip of the screen
//! around the caret's line and the same text drawn in the hint's font both become a vertical profile of "ink"; the
//! shift that fits the drawn profile to the screen's one is how far the field's text really is from where the caret
//! rectangle puts it.
//! For a guessed Qt family, the same profiles also calibrate its visible glyph height;
//! the substitute family's line metrics need not match those of the unknown field font.
//!
//! Pure arithmetic on grey pixels; the Windows side takes the strip, draws the text and passes both in.

use crate::{FitRange, Rect};
use std::ops::RangeInclusive;

/// A pixel is ink when it differs from the background by more than this (16 of 255).
pub const INK_LEVEL: u8 = 16;
/// A horizontal run of ink longer than this many ems is a line or a frame, not text (1.5 of the norm).
pub const LONG_RUN_EM: f32 = 1.5;

/// Thresholds of a fit taken as reliable (chosen by measurement).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    /// Lowest R² of the screen's profile against the drawn one at the best shift.
    pub min_r2: f32,
    /// Highest root mean square error of the two profiles (both 0…1) at the best shift.
    pub max_rmse: f32,
    /// Lowest lead of the best R² over the best one at a shift more than `exclusion` pixels away: one line of text
    /// fits at one place only; a strip with several alike lines fits at each and is not reliable.
    pub min_margin: f32,
}

/// Defaults.
pub const THRESHOLDS: Thresholds = Thresholds { min_r2: 0.6, max_rmse: 0.3, min_margin: 0.1 };

/// Grey from 32-bit pixels (blue, green, red, alpha), the luma of BT.601.
pub fn gray_from_bgra(bgra: &[u8]) -> Vec<u8> {
    bgra.chunks_exact(4)
        .map(|p| ((p[2] as u32 * 299 + p[1] as u32 * 587 + p[0] as u32 * 114) / 1000) as u8)
        .collect()
}

/// The vertical ink profile of a grey picture.
#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    /// Ink of every row, the fullest row 1.0; all zero without ink.
    pub rows: Vec<f32>,
    /// The most frequent grey value.
    pub background: u8,
    /// The background is dark (a dark theme): text is lighter than it.
    pub dark: bool,
    /// Largest difference from the background seen, 0…255.
    pub contrast: u8,
    /// Ink before normalizing: the sum over the picture of the differences from the background of the ink pixels,
    /// in units of full contrast (255).
    pub total: f32,
}

/// The ink profile of `gray` (`width` × `height`, rows top to bottom): the background is the most frequent value
/// (a histogram of 256 bins); a pixel differing from it by more than [`INK_LEVEL`] is ink and weighs its difference
/// (anti-aliased edges count in part); runs of ink longer than `long_run` pixels in a row are lines and frames and
/// count nothing. A dark background needs no inversion: the difference is taken either way.
pub fn profile(gray: &[u8], width: usize, height: usize, long_run: usize) -> Profile {
    profile_masked(gray, width, height, long_run, &[])
}

/// [`profile`] with the pixels inside `masks` (picture coordinates) left out: not in the background's histogram, never
/// ink, and they end a run of ink (WritePilot's own hint still on the screen).
pub fn profile_masked(gray: &[u8], width: usize, height: usize, long_run: usize, masks: &[Rect]) -> Profile {
    let masked = |x: usize, y: usize| {
        let (x, y) = (x as i32, y as i32);
        masks.iter().any(|m| x >= m.x && x < m.x + m.w && y >= m.y && y < m.y + m.h)
    };
    let mut histogram = [0u32; 256];
    for (i, &g) in gray.iter().take(width * height).enumerate() {
        if width > 0 && !masked(i % width, i / width) {
            histogram[g as usize] += 1;
        }
    }
    let background = (0..256).max_by_key(|&v| (histogram[v], std::cmp::Reverse(v))).unwrap_or(0) as u8;
    let mut rows = vec![0f32; height];
    let mut contrast = 0u8;
    for (y, row) in rows.iter_mut().enumerate() {
        let line = &gray[y * width..(y * width + width).min(gray.len())];
        let (mut sum, mut run_sum, mut run_len) = (0f32, 0f32, 0usize);
        let end_run = |sum: &mut f32, run_sum: &mut f32, run_len: &mut usize| {
            if *run_len <= long_run {
                *sum += *run_sum;
            }
            (*run_sum, *run_len) = (0.0, 0);
        };
        for (x, &g) in line.iter().enumerate() {
            if masked(x, y) {
                end_run(&mut sum, &mut run_sum, &mut run_len);
                continue;
            }
            let d = g.abs_diff(background);
            contrast = contrast.max(d);
            if d > INK_LEVEL {
                run_sum += d as f32 / 255.0;
                run_len += 1;
            } else {
                end_run(&mut sum, &mut run_sum, &mut run_len);
            }
        }
        end_run(&mut sum, &mut run_sum, &mut run_len);
        *row = sum;
    }
    let total: f32 = rows.iter().sum();
    let max = rows.iter().copied().fold(0f32, f32::max);
    if max > 0.0 {
        rows.iter_mut().for_each(|r| *r /= max);
    }
    Profile { rows, background, dark: background < 128, contrast, total }
}

/// The best shift of a drawn profile against the screen's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit {
    /// Pixels the screen's text is below the drawn one (negative: above), refined between whole pixels.
    pub shift: f32,
    pub r2: f32,
    pub rmse: f32,
    /// Lead of the best R² over the best one more than `exclusion` pixels away (the whole R² when no shift is that
    /// far).
    pub margin: f32,
}

impl Fit {
    pub fn reliable(&self, t: &Thresholds) -> bool {
        self.r2 >= t.min_r2 && self.rmse <= t.max_rmse && self.margin >= t.min_margin
    }

    /// Whole pixels to move the baseline by: a shift under [`MIN_SHIFT`] is the rounding of two renderings of the same
    /// line, not a misplaced one, and moves nothing.
    pub fn pixels(&self) -> i32 {
        if self.shift.abs() < MIN_SHIFT { 0 } else { self.shift.round() as i32 }
    }
}

/// The smallest fitted shift acted on, pixels. Segoe UI test fields fit at 0 ± 0.72, the
/// rounding of two renderings of one line. Telegram fits its true line at −0.98 from one predicted
/// baseline and −1.98 from the next pixel's (the same line both times), so 1.0 left the first 1 px off and the hint
/// jumped by a pixel when the guessed size moved the prediction; above that rounding noise, below a whole pixel.
pub const MIN_SHIFT: f32 = 0.85;

/// Pixels left of the caret kept out of the strip: the field's own blinking caret is not text.
pub const CARET_GAP: i32 = 2;
/// The tallest strip of a [`FitRange::Field`] fit, in the font's lines.
pub const FIELD_LINES: f32 = 10.0;
/// Rows around the caret's line rectangle taken into the strip (1.0).
pub const LINE_PAD: i32 = 1;

/// Where the screen is taken for a fit and which shifts are tried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Strip {
    pub x0: i32,
    pub x1: i32,
    pub y0: i32,
    pub y1: i32,
    pub shifts: RangeInclusive<i32>,
    /// Parts of the strip (its own coordinates, from `x0`, `y0`) where WritePilot's hint is still on the screen: left
    /// out of both profiles ([`profile_masked`]).
    pub masks: Vec<Rect>,
}

/// The strip of a fit: across the text before the caret (`before`, its rectangle) up to the caret without
/// [`CARET_GAP`]; down the rows a shift of the drawn line (top `predicted − ascent`, bottom `predicted + descent`) may
/// reach. `own`: where WritePilot's hint from the last frame is still painted on the screen (when it is not hidden from
/// capture, its grey text there is not the field's): each part inside the strip, widened by [`CARET_GAP`] to the left,
/// becomes a mask ([`Strip::masks`]) — by rows and columns, not by its left edge alone (a wrapped hint
/// starts left of the text and was not left out; a panel touching the bottom rows cut the whole width).
///
/// [`FitRange::Line`]: half a font line up and down, and the whole of the caret's rectangle with
/// [`LINE_PAD`] — Notepad (`RichEditD2DPT`) gives an 80 px line for a 44 px font line and draws the text at its bottom,
/// 36 px below where the rectangle's top puts it; never beyond the field's top or bottom when the field holds the caret
/// (no text of the field is there, a toolbar may be); a shift never larger than the font's line. Half a
/// line either way alone left Notepad's text out of the strip.
#[allow(clippy::too_many_arguments)] // the field's rectangles and the drawn line's numbers, each separate
pub fn strip(
    caret: Rect,
    before: Rect,
    field: Rect,
    own: &[Rect],
    predicted: i32,
    ascent: i32,
    descent: i32,
    line: f32,
    range: FitRange,
 ) -> Result<Strip, String> {
    strip_with_visual_row(caret,before,field,own,predicted,ascent,descent,line,range,None)
}

/// A visual text row belongs to the field when it lies within the field's width and its middle is inside the field's
/// height. The text line a provider reports may stick out of the block it sits in: Notion's page title
/// gives a 65 px line (325..390) for a 58 px `h1` (329..387), a wrapped title its second line 382..447 for a field
/// ending at 445. The middle keeps out the rows of a neighbouring block, which at most touch the field's edge.
pub(crate) fn row_in_field(row: Rect, field: Rect) -> bool {
    let (Some(row_right), Some(field_right)) = (row.x.checked_add(row.w), field.x.checked_add(field.w)) else { return false };
    let (Some(twice_middle), Some(field_bottom)) = (row.y.checked_mul(2).and_then(|y| y.checked_add(row.h)), field.y.checked_add(field.h))
    else { return false };
    row.w > 0 && row.h > 0 && field.h > 0
        && row.x >= field.x && row_right <= field_right
        && twice_middle >= field.y.saturating_mul(2) && twice_middle <= field_bottom.saturating_mul(2)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn strip_with_visual_row(caret:Rect,before:Rect,field:Rect,own:&[Rect],
    predicted:i32,ascent:i32,descent:i32,line:f32,range:FitRange,row:Option<Rect>)->Result<Strip,String> {
    let (top, bottom) = (predicted - ascent, predicted + descent);
    let half = (line * 0.5).round().max(1.0) as i32;
    let (mut y0, mut y1) = match range {
        FitRange::Line => {
            let reach = line.round().max(1.0) as i32;
            let mut y0 = (top - half).min(caret.y - LINE_PAD).max(top - reach);
            let mut y1 = (bottom + half).max(caret.y + caret.h + LINE_PAD).min(bottom + reach);
            if field.h > 0 && field.y <= caret.y && caret.y + caret.h <= field.y + field.h {
                y0 = y0.max(field.y - LINE_PAD);
                y1 = y1.min(field.y + field.h + LINE_PAD);
            }
            (y0.min(top), y1.max(bottom))
        }
        FitRange::Field => {
            let t = field.y.min(top);
            let b = (field.y + field.h).max(bottom).min(t + (FIELD_LINES * line) as i32);
            (t, b.max(bottom))
        }
    };
    if let Some(row)=row {
        if !row_in_field(row, field) {
            return Err("visual row is outside the field".into());
        }
        y0=y0.min(row.y-LINE_PAD);
        y1=y1.max(row.y+row.h+LINE_PAD);
    }
    let x0 = before.x;
    let x1 = (before.x + before.w).min(caret.x) - CARET_GAP;
    if x1 - x0 < 4 {
        return Err("no room before the caret".into());
    }
    let masks: Vec<Rect> = own
        .iter()
        .filter_map(|o| {
            let (l, t) = ((o.x - CARET_GAP).max(x0), o.y.max(y0));
            let (r, b) = ((o.x + o.w).min(x1), (o.y + o.h).min(y1));
            (r > l && b > t).then(|| Rect { x: l - x0, y: t - y0, w: r - l, h: b - t })
        })
        .collect();
    // columns where the drawn line's rows are all masked hold nothing to fit
    let (line_t, line_b) = (top.max(y0) - y0, bottom.min(y1) - y0);
    let free = (0..x1 - x0)
        .filter(|&x| !masks.iter().any(|m| x >= m.x && x < m.x + m.w && m.y <= line_t && m.y + m.h >= line_b))
        .count();
    if free < 4 {
        return Err("no room before the caret".into());
    }
    Ok(Strip { x0, x1, y0, y1, shifts: (y0 - top)..=(y1 - bottom), masks })
}

/// What the fit of one shown hint did, for the frame and the geometry log.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Outcome {
    /// The fit, when there was something to fit (a strip with ink, a drawn text).
    pub fit: Option<Fit>,
    /// Pixels the baseline was moved by (0 when the fit was not reliable or not needed).
    pub applied: i32,
    pub reliable: bool,
    /// Taken from the cache of the field's line, no new screenshot.
    pub cached: bool,
    /// The screenshot, the drawing and the fit, milliseconds (0 from the cache).
    pub ms: f64,
    /// Why nothing was fitted (no text before the caret, the capture failed).
    pub skipped: Option<String>,
    /// The hint went to the panel because a reliable fit was required and there was none.
    pub to_panel: bool,
    /// The background of the screen's strip (its most frequent grey), whenever the strip was taken: the hint's ink
    /// when the field tells no text colour.
    pub background: Option<u8>,
    /// An unknown or substituted font calibrated to the field's visible glyphs, rather than equating
    /// the unknown field font's caret height with the substitute font's line metrics.
    pub font_size_px: Option<f32>,
    /// Horizontal scale retaining the settled source advance after raster height calibration.
    pub font_width_scale: Option<f32>,
}

/// Rows carrying at least this fraction of the local peak form the main body band.
/// The quarter-peak rule also defines the measured baseline in the pixel tests;
/// sparse caps/descenders must not conceal a smaller lowercase body in another family.
pub const MAIN_INK_SHARE: f32 = 0.25;

/// Heights of the same text's main ink band in the screen and reference profiles.
/// Sparse ascenders/descenders and detached accents are outside the body band. The fitted shift selects
/// the corresponding screen line when the captured field contains several lines.
pub fn matched_ink_heights(screen: &[f32], reference: &[f32], shift: f32) -> Option<(usize, usize)> {
    fn band(rows: &[f32], seed: usize) -> Option<(usize, usize)> {
        if rows.get(seed).copied().unwrap_or(0.0) <= 0.0 { return None; }
        let threshold = rows[seed] * MAIN_INK_SHARE;
        let (mut start, mut end) = (seed, seed + 1);
        while start > 0 && rows[start - 1] >= threshold { start -= 1; }
        while end < rows.len() && rows[end] >= threshold { end += 1; }
        Some((start, end))
    }
    let peak = reference.iter().enumerate().filter(|(_, value)| **value > 0.0)
        .max_by(|a, b| a.1.total_cmp(b.1))?.0;
    let (first, last) = band(reference, peak)?;
    let from = (first as i32 + shift.round() as i32 - SCORE_PAD).max(0) as usize;
    let to = (last as i32 + shift.round() as i32 + SCORE_PAD).max(0) as usize;
    let screen_peak = screen.iter().enumerate().take(to).skip(from)
        .max_by(|a, b| a.1.total_cmp(b.1))?.0;
    let (top, bottom) = band(screen, screen_peak)?;
    let (screen_height, reference_height) = (bottom - top, last - first);
    // A dot or punctuation stroke carries no useful font-height measurement.
    (screen_height >= 4 && reference_height >= 4).then_some((screen_height, reference_height))
}

/// The drawn profile `reference` moved by `s` rows, read at row `y` of the screen's: zero outside it.
fn at(reference: &[f32], y: usize, s: i32) -> f32 {
    let i = y as i64 - s as i64;
    if i < 0 { 0.0 } else { reference.get(i as usize).copied().unwrap_or(0.0) }
}

/// Rows of the screen's profile a shift is scored on, beyond the drawn line's ink: a little room to see that the
/// screen's line ends where the drawn one does.
pub const SCORE_PAD: i32 = 2;

/// Pearson's r and the RMSE of `screen` against `reference` moved by `s`, over the rows of `screen` the moved
/// reference's ink covers (`ink`, its first and last row) plus [`SCORE_PAD`]: the lines above and below in a
/// multi-line field are not the caret's line and say nothing against a shift.
fn score(screen: &[f32], reference: &[f32], s: i32, ink: (i32, i32)) -> (f32, f32) {
    let from = (ink.0 + s - SCORE_PAD).max(0) as usize;
    let to = ((ink.1 + s + SCORE_PAD + 1).max(0) as usize).min(screen.len());
    if from >= to {
        return (0.0, 1.0);
    }
    let n = (to - from) as f64;
    let (mut sx, mut sy, mut sxx, mut syy, mut sxy, mut se) = (0f64, 0f64, 0f64, 0f64, 0f64, 0f64);
    for (y, &a) in screen.iter().enumerate().take(to).skip(from) {
        let (a, b) = (a as f64, at(reference, y, s) as f64);
        sx += a;
        sy += b;
        sxx += a * a;
        syy += b * b;
        sxy += a * b;
        se += (a - b) * (a - b);
    }
    let cov = sxy - sx * sy / n;
    let (va, vb) = (sxx - sx * sx / n, syy - sy * sy / n);
    let r = if va > 0.0 && vb > 0.0 { cov / (va * vb).sqrt() } else { 0.0 };
    (r as f32, (se / n).sqrt() as f32)
}

/// The shift in `shifts` at which `reference` (drawn in a picture as tall as the screen's strip, at the place the caret
/// rectangle predicts) fits `screen` best, by R² (a negative correlation counts as none), each shift scored on the
/// rows its moved line covers. `None` when either profile is flat or the range is empty.
pub fn fit(screen: &[f32], reference: &[f32], shifts: RangeInclusive<i32>, exclusion: i32) -> Option<Fit> {
    if screen.is_empty() || shifts.is_empty() {
        return None;
    }
    let first = reference.iter().position(|&r| r > 0.0)? as i32;
    let last = reference.iter().rposition(|&r| r > 0.0)? as i32;
    let scored: Vec<(i32, f32, f32)> = shifts
        .clone()
        .map(|s| {
            let (r, e) = score(screen, reference, s, (first, last));
            (s, if r > 0.0 { r * r } else { 0.0 }, e)
        })
        .collect();
    let &(best, r2, rmse) = scored.iter().max_by(|a, b| a.1.total_cmp(&b.1).then(b.0.abs().cmp(&a.0.abs())))?;
    if r2 <= 0.0 {
        return None;
    }
    let other = scored.iter().filter(|(s, ..)| (s - best).abs() > exclusion).map(|x| x.1).fold(None, |m: Option<f32>, v| {
        Some(m.map_or(v, |m| m.max(v)))
    });
    let margin = r2 - other.unwrap_or(0.0);
    // a parabola through the best whole shift and its neighbours
    let r2_of = |s: i32| scored.iter().find(|x| x.0 == s).map(|x| x.1);
    let shift = match (r2_of(best - 1), r2_of(best + 1)) {
        (Some(l), Some(r)) => {
            let d = l - 2.0 * r2 + r;
            if d < 0.0 { best as f32 + (0.5 * (l - r) / d).clamp(-0.5, 0.5) } else { best as f32 }
        }
        _ => best as f32,
    };
    Some(Fit { shift, r2, rmse, margin })
}

/// Two glyphs cannot use the usual half-line exclusion to dismiss another
/// nearby baseline. Compare every distinct local maximum, and reject a flat
/// winning plateau, while keeping the normal R²/RMSE/margin thresholds.
#[cfg(any(windows, test))]
pub(crate) fn fit_short(screen: &[f32], reference: &[f32], shifts: RangeInclusive<i32>, exclusion: i32) -> Option<Fit> {
    let mut fitted = fit(screen, reference, shifts.clone(), exclusion)?;
    let first = reference.iter().position(|&r| r > 0.0)? as i32;
    let last = reference.iter().rposition(|&r| r > 0.0)? as i32;
    let scored: Vec<_> = shifts.map(|shift| {
        let (r, _) = score(screen, reference, shift, (first, last));
        (shift, if r > 0.0 { r * r } else { 0.0 })
    }).collect();
    let best = scored.iter().enumerate()
        .max_by(|(_, a), (_, b)| a.1.total_cmp(&b.1).then(b.0.abs().cmp(&a.0.abs())))?.0;
    let (mut index, mut competitor) = (0, 0.0f32);
    while index < scored.len() {
        let mut end = index + 1;
        while end < scored.len() && scored[end].1 == scored[index].1 { end += 1; }
        let peak = scored[index].1;
        let is_peak = (index == 0 || peak > scored[index - 1].1)
            && (end == scored.len() || peak > scored[end].1);
        if is_peak {
            if (index..end).contains(&best) {
                if end - index > 1 { fitted.margin = 0.0; }
            } else { competitor = competitor.max(peak); }
        }
        index = end;
    }
    fitted.margin = fitted.margin.min(fitted.r2 - competitor);
    Some(fitted)
}

/// The plate under the hint in the line : the piece of
/// the screen under the hint is blurred and filled black or white at half opacity, by its mean brightness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plate {
    /// Mean brightness below one half: a dark background.
    Black,
    White,
}

/// Pixels left out at each edge of the piece under the hint before the evenness check.
pub const PLATE_INSET: usize = 4;
/// Largest spread of brightness, of 255, that still counts as an even background, which needs no plate.
pub const PLATE_EVEN_SPREAD: u8 = 12;
/// Least share of the piece outside `masks` for a decision; less, and the screen under the hint is mostly our own
/// hint still painted there.
pub const PLATE_MIN_SEEN: f32 = 0.25;

/// What the screen under the hint asks for: `Some(None)` — an even background, no plate; `Some(Some(p))` — plate `p`;
/// `None` — too little of the piece is seen (outside `masks`, the hint's own painting) to decide.
pub fn plate_under(gray: &[u8], width: usize, height: usize, masks: &[Rect]) -> Option<Option<Plate>> {
    let masked = |x: usize, y: usize| {
        let (x, y) = (x as i32, y as i32);
        masks.iter().any(|m| x >= m.x && x < m.x + m.w && y >= m.y && y < m.y + m.h)
    };
    let (mut lo, mut hi, mut sum, mut seen) = (u8::MAX, u8::MIN, 0u64, 0usize);
    let inner = (PLATE_INSET..width.saturating_sub(PLATE_INSET), PLATE_INSET..height.saturating_sub(PLATE_INSET));
    let total = inner.0.len() * inner.1.len();
    for y in inner.1.clone() {
        for x in inner.0.clone() {
            let Some(&g) = gray.get(y * width + x) else { continue };
            if masked(x, y) {
                continue;
            }
            lo = lo.min(g);
            hi = hi.max(g);
            sum += u64::from(g);
            seen += 1;
        }
    }
    if total == 0 || (seen as f32) < PLATE_MIN_SEEN * total as f32 {
        return None;
    }
    if hi - lo <= PLATE_EVEN_SPREAD {
        return Some(None);
    }
    // a blur keeps the mean: the mean of the piece is the mean of its blurred picture
    let mean = sum as f32 / seen as f32 / 255.0;
    Some(Some(if mean < 0.5 { Plate::Black } else { Plate::White }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyph_height_uses_the_fitted_line_and_excludes_detached_accents() {
        let mut screen = vec![0.0; 80];
        screen[3..12].fill(1.0); // a different, stronger line in the same captured field
        screen[20..43].fill(0.6);
        screen[16..18].fill(0.2); // detached accent of the fitted line
        let mut reference = vec![0.0; 80];
        reference[10..12].fill(0.2);
        reference[16..33].fill(1.0);
        assert_eq!(matched_ink_heights(&screen, &reference, 5.0), Some((23, 17)));
        assert_eq!(matched_ink_heights(&[0.0; 20], &reference, 0.0), None);
        assert_eq!(matched_ink_heights(&[1.0; 3], &[1.0; 3], 0.0), None);
    }

    #[test]
    fn equal_full_spans_do_not_hide_a_smaller_body_in_a_substitute_family() {
        // SF Pro / Segoe UI `Many letters`: both full spans are25px,
        // but the native lowercase body is14px and the substitute's13px.
        let mut native = vec![0.0; 40];
        native[5..11].fill(0.1); native[11..25].fill(1.0); native[25..30].fill(0.1);
        let mut substitute = vec![0.0; 40];
        substitute[5..10].fill(0.1); substitute[10..23].fill(1.0); substitute[23..30].fill(0.1);
        assert_eq!(matched_ink_heights(&native,&substitute,0.0),Some((14,13)));
    }

    /// A grey picture `w` × `h` on `bg` with "text": glyph-like blocks of `ink` whose x-height band is rows
    /// `base - xh .. base`, ascenders up to `base - asc` every fourth column pair, a descender every seventh.
    fn text(w: usize, h: usize, bg: u8, ink: u8, base: i32, xh: i32, asc: i32) -> Vec<u8> {
        let mut g = vec![bg; w * h];
        let mut put = |x: usize, y: i32| {
            if y >= 0 && (y as usize) < h {
                g[y as usize * w + x] = ink;
            }
        };
        for x in 2..w.saturating_sub(2) {
            let glyph = x % 6;
            if glyph == 5 {
                continue; // the gap between glyphs
            }
            let top = if x % 24 < 3 { base - asc } else { base - xh };
            let bottom = if x % 42 < 2 { base + xh / 2 } else { base };
            // a stem on the glyph's left, a bowl's top and bottom across it
            for y in top..bottom {
                if glyph == 0 || y == top || y == bottom - 1 {
                    put(x, y);
                }
            }
        }
        g
    }

    fn prof(g: &[u8], w: usize, h: usize) -> Profile {
        profile(g, w, h, (LONG_RUN_EM * 20.0) as usize)
    }

    #[test]
    fn a_known_shift_is_found_to_the_pixel() {
        let (w, h) = (300, 90);
        let reference = prof(&text(w, h, 255, 0, 50, 10, 16), w, h);
        for d in [-12, -3, 0, 4, 11] {
            let screen = prof(&text(w, h, 255, 0, 50 + d, 10, 16), w, h);
            let f = fit(&screen.rows, &reference.rows, -20..=20, 5).unwrap();
            assert!((f.shift - d as f32).abs() < 0.5, "shift {d}: {f:?}");
            assert!(f.r2 > 0.99 && f.rmse < 0.01, "{f:?}");
            assert!(f.reliable(&THRESHOLDS), "{f:?}");
        }
    }

    #[test]
    fn a_dark_theme_gives_the_same_profile_and_shift() {
        let (w, h) = (300, 90);
        let light = prof(&text(w, h, 250, 30, 47, 10, 16), w, h);
        let dark = prof(&text(w, h, 30, 230, 47, 10, 16), w, h);
        assert!(!light.dark && dark.dark);
        assert_eq!((light.background, dark.background), (250, 30));
        let reference = prof(&text(w, h, 255, 0, 40, 10, 16), w, h);
        let a = fit(&light.rows, &reference.rows, -20..=20, 5).unwrap();
        let b = fit(&dark.rows, &reference.rows, -20..=20, 5).unwrap();
        assert_eq!((a.shift.round(), b.shift.round()), (7.0, 7.0), "{a:?} {b:?}");
    }

    #[test]
    fn a_frame_line_across_the_strip_counts_nothing() {
        let (w, h) = (300, 90);
        let mut g = text(w, h, 255, 0, 50, 10, 16);
        // a border line two rows thick under the text, the whole width
        for y in [70, 71] {
            g[y * w..(y + 1) * w].fill(90);
        }
        let p = prof(&g, w, h);
        assert_eq!((p.rows[70], p.rows[71]), (0.0, 0.0));
        let reference = prof(&text(w, h, 255, 0, 48, 10, 16), w, h);
        let f = fit(&p.rows, &reference.rows, -20..=20, 5).unwrap();
        assert_eq!(f.shift.round(), 2.0, "{f:?}");
        assert!(f.reliable(&THRESHOLDS), "{f:?}");
    }

    #[test]
    fn faint_pixels_are_not_ink() {
        let (w, h) = (100, 20);
        let mut g = vec![200u8; w * h];
        g[5 * w + 10] = 200 - INK_LEVEL; // exactly at the level: not ink
        g[6 * w + 10] = 200 - INK_LEVEL - 1;
        let p = prof(&g, w, h);
        assert_eq!(p.rows.iter().filter(|&&r| r > 0.0).count(), 1);
        assert_eq!(p.rows[6], 1.0);
    }

    #[test]
    fn no_ink_fits_nothing() {
        let (w, h) = (100, 40);
        let empty = prof(&vec![240u8; w * h], w, h);
        assert_eq!(empty.total, 0.0);
        let reference = prof(&text(w, h, 255, 0, 25, 8, 12), w, h);
        assert_eq!(fit(&empty.rows, &reference.rows, -10..=10, 4), None);
        assert_eq!(fit(&reference.rows, &reference.rows, 3..=2, 4), None, "an empty range");
    }

    #[test]
    fn several_alike_lines_in_the_strip_are_not_reliable() {
        // a tall field with three lines of the same text 30 rows apart: the drawn line fits each of them
        let (w, h) = (300, 140);
        let mut g = text(w, h, 255, 0, 40, 10, 16);
        for base in [70, 100] {
            let more = text(w, h, 255, 0, base, 10, 16);
            for (a, b) in g.iter_mut().zip(more) {
                *a = (*a).min(b);
            }
        }
        let reference = prof(&text(w, h, 255, 0, 40, 10, 16), w, h);
        let f = fit(&prof(&g, w, h).rows, &reference.rows, -30..=90, 10).unwrap();
        assert!(f.margin < THRESHOLDS.min_margin, "{f:?}");
        assert!(!f.reliable(&THRESHOLDS));
    }

    #[test]
    fn two_nearby_perfect_ink_bands_cannot_certify_a_short_baseline() {
        let mut screen = vec![0.0; 40];
        screen[8..11].copy_from_slice(&[0.5, 1.0, 0.5]);
        screen[16..19].copy_from_slice(&[0.5, 1.0, 0.5]);
        let mut reference = vec![0.0; 40];
        reference[9..12].copy_from_slice(&[0.5, 1.0, 0.5]);
        let fitted = fit_short(&screen, &reference, -10..=15, 12).unwrap();
        assert!(!fitted.reliable(&THRESHOLDS), "two equal nearby baselines are ambiguous: {fitted:?}");
    }

    #[test]
    fn a_unique_short_profile_keeps_its_measured_shift_and_original_thresholds() {
        let mut reference = vec![0.0; 40];
        reference[12..19].copy_from_slice(&[0.1, 0.6, 0.2, 1.0, 0.3, 0.7, 0.2]);
        let mut screen = vec![0.0; 40];
        screen[15..22].copy_from_slice(&reference[12..19]);
        let fitted = fit_short(&screen, &reference, -10..=15, 12).unwrap();
        assert!(fitted.reliable(&THRESHOLDS), "{fitted:?}");
        assert_eq!(fitted.pixels(), 3);
    }

    #[test]
    fn a_far_shift_in_a_tall_field_is_found_when_the_line_is_alone() {
        // Telegram's proxy fields: the caret stands 74 px above the text it belongs to
        let (w, h) = (400, 126);
        let reference = prof(&text(w, h, 255, 0, 26, 14, 22), w, h);
        let screen = prof(&text(w, h, 255, 0, 100, 14, 22), w, h);
        let f = fit(&screen.rows, &reference.rows, -4..=98, 14).unwrap();
        assert_eq!(f.shift.round(), 74.0, "{f:?}");
        assert!(f.reliable(&THRESHOLDS), "{f:?}");
    }

    #[test]
    fn a_different_text_in_the_same_place_does_not_fit_as_well() {
        // other glyph proportions (taller x-height) on the same baseline: the shift stays near 0, R² drops
        let (w, h) = (300, 90);
        let reference = prof(&text(w, h, 255, 0, 50, 10, 16), w, h);
        let screen = prof(&text(w, h, 255, 0, 50, 13, 18), w, h);
        let f = fit(&screen.rows, &reference.rows, -20..=20, 5).unwrap();
        assert!(f.shift.abs() <= 2.0, "{f:?}");
        assert!(f.r2 < 0.99, "{f:?}");
    }

    #[test]
    fn a_shift_under_a_pixel_moves_nothing() {
        let f = |shift| Fit { shift, r2: 1.0, rmse: 0.0, margin: 1.0 };
        // 0.57 and 0.72: rounding noise of a test field; −0.98: Telegram's line one pixel up
        assert_eq!(
            [f(0.57).pixels(), f(-0.72).pixels(), f(-0.98).pixels(), f(1.0).pixels(), f(-1.97).pixels(), f(74.2).pixels()],
            [0, 0, -1, 1, -2, 74]
        );
    }

    #[test]
    fn the_lines_above_and_below_in_a_multi_line_field_do_not_spoil_the_fit() {
        // the caret's line between two other lines one line step away, all three in the strip
        let (w, h) = (300, 120);
        let mut g = text(w, h, 255, 0, 62, 10, 16);
        for base in [30, 94] {
            let other = text(w, h, 255, 0, base, 9, 15);
            for (a, b) in g.iter_mut().zip(other) {
                *a = (*a).min(b);
            }
        }
        let reference = prof(&text(w, h, 255, 0, 59, 10, 16), w, h);
        let f = fit(&prof(&g, w, h).rows, &reference.rows, -12..=12, 12).unwrap();
        assert_eq!(f.pixels(), 3, "{f:?}");
        assert!(f.reliable(&THRESHOLDS), "{f:?}");
    }

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    /// Notepad at 216 dpi, Segoe UI 11 pt (ascent 36, descent 8, line 44): the line rectangle is
    /// 80 px from 764, the predicted baseline 800, the text's baseline on the screen about 836. The strip reaches it.
    #[test]
    fn a_tall_line_rectangle_is_searched_down_to_its_bottom() {
        let (caret, before, field) = (r(1704, 764, 1, 80), r(1206, 764, 498, 80), r(1170, 764, 1486, 1046));
        let s = strip(caret, before, field, &[], 800, 36, 8, 44.0, FitRange::Line).unwrap();
        assert!(s.shifts.contains(&36), "{s:?}");
        assert_eq!((s.y0, s.y1), (763, 845), "from the field's top, not the toolbar above it, to the rectangle's bottom");
        assert_eq!(s.shifts, -1..=37);
        assert_eq!((s.x0, s.x1), (1206, 1702));
    }

    /// An ordinary field (the caret as tall as the font's line) keeps half a line up and down.
    #[test]
    fn a_caret_as_tall_as_the_line_keeps_half_a_line() {
        let (caret, before, field) = (r(300, 200, 1, 44), r(100, 200, 200, 44), r(90, 150, 600, 300));
        let s = strip(caret, before, field, &[], 236, 36, 8, 44.0, FitRange::Line).unwrap();
        assert_eq!(s.shifts, -22..=22);
        assert_eq!((s.y0, s.y1), (178, 266));
    }

    /// Never more than the font's line, however tall the caret's rectangle.
    #[test]
    fn the_shift_never_passes_the_line() {
        let (caret, before) = (r(300, 0, 1, 400), r(100, 0, 200, 400));
        let s = strip(caret, before, r(0, 0, 0, 0), &[], 36, 36, 8, 44.0, FitRange::Line).unwrap();
        assert_eq!(s.shifts, -22..=44, "half a line up (the rectangle starts above), a line down at most");
    }

    /// The hint of the last frame (from the last caret on) is masked in the strip, with the caret's gap left of it.
    #[test]
    fn the_hint_still_on_the_screen_is_left_out() {
        let (caret, before, field) = (r(1704, 764, 1, 80), r(1206, 764, 498, 80), r(1170, 764, 1486, 1046));
        let s = strip(caret, before, field, &[r(1680, 760, 300, 88)], 800, 36, 8, 44.0, FitRange::Line).unwrap();
        assert_eq!((s.x0, s.x1, s.y0, s.y1), (1206, 1702, 763, 845));
        assert_eq!(s.masks, [r(1678 - 1206, 0, 1702 - 1678, 82)]);
        let far = strip(caret, before, field, &[r(1680, 2000, 300, 88)], 800, 36, 8, 44.0, FitRange::Line).unwrap();
        assert_eq!(far.masks, [], "a window on another line takes nothing");
        assert!(strip(caret, before, field, &[r(1100, 700, 700, 200)], 800, 36, 8, 44.0, FitRange::Line).is_err(), "the whole line under the hint");
    }

    /// A wrapped hint's window starts at the line's head, left of the text before the
    /// caret; its ink there (the second line, below) was not left out, the hint fitted itself. Its parts are masked
    /// whatever their left edge.
    #[test]
    fn a_wrapped_hint_starting_left_of_the_text_is_masked() {
        let (caret, before, field) = (r(1704, 764, 1, 80), r(1206, 764, 498, 80), r(1170, 764, 1486, 1046));
        // the second line of the hint from the field's head, its top inside the strip's lower rows
        let second = r(1180, 836, 900, 44);
        let s = strip(caret, before, field, &[r(1700, 764, 600, 44), second], 800, 36, 8, 44.0, FitRange::Line).unwrap();
        assert_eq!((s.x0, s.x1), (1206, 1702), "the strip keeps its width");
        assert_eq!(s.masks, [r(1698 - 1206, 1, 4, 44), r(0, 836 - 763, 496, 845 - 836)]);
    }

    /// A window touching only the strip's edge rows masks those rows; before, it cut the strip to its
    /// left edge for every row, and a required fit sent the hint to the panel again and again.
    #[test]
    fn a_window_on_the_edge_rows_masks_only_those_rows() {
        let (caret, before, field) = (r(1704, 764, 1, 80), r(1206, 764, 498, 80), r(1170, 764, 1486, 1046));
        let panel = r(1300, 840, 600, 300);
        let s = strip(caret, before, field, &[panel], 800, 36, 8, 44.0, FitRange::Line).unwrap();
        assert_eq!((s.x0, s.x1), (1206, 1702));
        assert_eq!(s.masks, [r(1298 - 1206, 840 - 763, 1702 - 1298, 845 - 840)]);
    }

    /// Masked pixels are neither ink nor background: the profile is the one of the picture without them.
    #[test]
    fn masked_pixels_count_nothing() {
        let (w, h) = (40, 10);
        let mut g = vec![255u8; w * h];
        for x in 0..10 {
            g[2 * w + x] = 0; // the field's text, row 2
        }
        for x in 20..30 {
            g[7 * w + x] = 0; // the hint's grey text, row 7
        }
        let full = profile(&g, w, h, 100);
        assert!(full.rows[7] > 0.0);
        let masked = profile_masked(&g, w, h, 100, &[Rect { x: 18, y: 5, w: 22, h: 5 }]);
        assert_eq!(masked.rows[7], 0.0);
        assert_eq!(masked.rows[2], 1.0);
        assert_eq!(masked.background, 255);
    }

    /// A Qt field: the whole field, at most 10 lines.
    #[test]
    fn a_field_range_takes_the_field() {
        let (caret, before, field) = (r(1774, 1640, 1, 32), r(1500, 1640, 274, 32), r(1490, 1630, 900, 120));
        let s = strip(caret, before, field, &[], 1667, 27, 7, 34.0, FitRange::Field).unwrap();
        assert_eq!((s.y0, s.y1), (1630, 1750));
        assert_eq!(s.shifts, -10..=76);
    }

    #[test]
    fn grey_is_the_luma_of_bt601() {
        assert_eq!(gray_from_bgra(&[0, 0, 255, 255, 255, 0, 0, 255, 0, 255, 0, 255, 10, 10, 10, 255]), vec![76, 29, 149, 10]);
    }
    #[test]
    fn plate_under_the_hint_by_the_screen() {
        // an even background, within 12 of 255 after the 4 px edge: no plate
        let (w, h) = (40usize, 20usize);
        let mut even = vec![200u8; w * h];
        for (i, g) in even.iter_mut().enumerate() {
            *g = 194 + (i % 7) as u8; // 194..=200
        }
        assert_eq!(plate_under(&even, w, h, &[]), Some(None));
        // dark text at the very edge is cut off by the inset and does not count
        let mut edge = even.clone();
        for x in 0..w {
            edge[x] = 0;
        }
        assert_eq!(plate_under(&edge, w, h, &[]), Some(None));
        // light text on a dark background: a busy piece, mean below a half → black
        let mut dark = vec![30u8; w * h];
        for y in 8..12 {
            for x in 6..30 {
                dark[y * w + x] = 230;
            }
        }
        assert_eq!(plate_under(&dark, w, h, &[]), Some(Some(Plate::Black)));
        // dark text on a light background → white
        let mut light = vec![240u8; w * h];
        for y in 8..12 {
            for x in 6..30 {
                light[y * w + x] = 20;
            }
        }
        assert_eq!(plate_under(&light, w, h, &[]), Some(Some(Plate::White)));
        // our own hint still painted over most of it: no decision
        let own = [Rect { x: 0, y: 0, w: 36, h: 20 }];
        assert_eq!(plate_under(&light, w, h, &own), None);
        // a masked busy part leaves the even rest: no plate
        let mask = [Rect { x: 6, y: 8, w: 24, h: 4 }];
        assert_eq!(plate_under(&light, w, h, &mask), Some(None));
        // a piece smaller than the insets: no decision
        assert_eq!(plate_under(&[0u8; 16], 4, 4, &[]), None);
    }
}

#[cfg(test)]
mod complete_visual_row_tests {
    use super::*;
    #[test]
    fn small_initial_substitute_still_captures_the_whole_proven_row_and_new_masks() {
        let caret=Rect{x:110,y:100,w:1,h:60};
        let row=Rect{x:10,y:100,w:100,h:60};let field=Rect{x:0,y:98,w:200,h:64};
        let own=[Rect{x:20,y:145,w:40,h:15}];
        let old=strip(caret,row,field,&own,116,16,4,20.0,FitRange::Line).unwrap();
        assert!(old.y1<160 && old.masks.is_empty());
        let full=strip_with_visual_row(caret,row,field,&own,116,16,4,20.0,FitRange::Line,Some(row)).unwrap();
        assert!(full.y0<=99 && full.y1>=161);
        assert!(full.masks.iter().any(|m|m.y==145-full.y0 && m.h==15));
    }

    // Notion 7.44 page title, 96 dpi: field (h1) and the text line UIA reports.
    const TITLE: Rect = Rect { x: 516, y: 329, w: 864, h: 58 };

    #[test]
    fn a_title_line_taller_than_its_h1_is_the_fields_row() {
        let line = Rect { x: 525, y: 325, w: 698, h: 65 };
        assert!(row_in_field(line, TITLE));
        let caret = Rect { x: 1222, y: 325, w: 1, h: 65 };
        let strip = strip_with_visual_row(caret, line, TITLE, &[], 377, 40, 13, 54.0, FitRange::Line, Some(line)).unwrap();
        assert!(strip.y0 <= 324 && strip.y1 >= 391, "the whole row is captured: {strip:?}");
    }

    #[test]
    fn the_second_line_of_a_wrapped_title_is_the_fields_row() {
        let field = Rect { x: 516, y: 329, w: 864, h: 116 };
        assert!(row_in_field(Rect { x: 525, y: 382, w: 513, h: 65 }, field));
    }

    #[test]
    fn rows_of_neighbouring_blocks_and_outside_the_width_are_not_the_fields() {
        // the paragraph under the title (416..443) and a row whose middle is above the title
        assert!(!row_in_field(Rect { x: 525, y: 416, w: 289, h: 27 }, TITLE));
        assert!(!row_in_field(Rect { x: 525, y: 290, w: 300, h: 65 }, TITLE));
        assert!(!row_in_field(Rect { x: 500, y: 325, w: 300, h: 65 }, TITLE));
        assert!(!row_in_field(Rect { x: 1100, y: 325, w: 300, h: 65 }, TITLE));
        assert!(!row_in_field(Rect { x: 525, y: 325, w: 0, h: 65 }, TITLE));
        assert!(!row_in_field(Rect { x: 525, y: 325, w: 10, h: 65 }, Rect { h: 0, ..TITLE }));
        assert!(!row_in_field(Rect { x: i32::MAX, y: 325, w: 10, h: 65 }, TITLE));
    }
}
