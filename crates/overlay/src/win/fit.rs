//! The line's baseline fitted to the screen: a strip of the screen over the text
//! before the caret, the same text drawn in the hint's font in a picture of the strip's size at the place the caret
//! rectangle predicts, both reduced to ink profiles ([`crate::pixel`]); a reliable shift moves the caret's rectangles
//! before the hint is laid out. Normal rows keep the result per field and line;
//! a two-glyph row remeasures its baseline on every frame using only a proven font pair.

use crate::{
    FitRange, Placement, Rect, Request,
    geometry,
    pixel::{self, LONG_RUN_EM, Outcome, THRESHOLDS},
    win::text::{Face, Fonts},
};
use std::time::{Duration, Instant};
use windows::Win32::Graphics::{
    Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT},
    Direct2D::{
        D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
        D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE, D2D1_RENDER_TARGET_USAGE_NONE,
        D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory,
    },
    DirectWrite::IDWriteTextLayout,
    Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
    Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GdiFlush, HBITMAP, HDC, HGDIOBJ, SelectObject,
    },
};
use windows::Win32::Foundation::RECT;
use writepilot_core::screen::{CapturePlan, Rect as ScreenRect};

#[path = "fit_scope.rs"]
mod scope;

/// Fewest non-space characters for a normal fit. Two alphabetic glyphs require
/// an already calibrated font pair and independently proven current row.
const MIN_CHARS: usize = 3;
/// A line whose fit was not reliable is tried again once this many more characters stand before the caret.
const RETRY_CHARS: usize = 6;
/// Lines (field, caret's line, size, range) remembered.
const CACHE: usize = 32;
/// How long a kept fit is used before the line is captured again: the hint's ink comes from the background of the
/// same capture, and an application that changes its theme changes the background.
const REUSE: Duration = Duration::from_secs(2);

/// A software Direct2D target drawing into a 32-bit DIB whose pixels are read back.
struct Canvas {
    rt: ID2D1DCRenderTarget,
    dc: HDC,
    dib: Option<(HBITMAP, HGDIOBJ, *mut core::ffi::c_void, (i32, i32))>,
}

impl Canvas {
    fn new() -> windows::core::Result<Canvas> {
        // SAFETY: the factory and the DC render target are created with valid property structs; the memory DC is
        // deleted in Drop.
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let rt = factory.CreateDCRenderTarget(&props)?;
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return Err(windows::core::Error::from_thread());
            }
            Ok(Canvas { rt, dc, dib: None })
        }
    }

    fn release(&mut self) {
        if let Some((bitmap, old, ..)) = self.dib.take() {
            // SAFETY: restores the DC's own bitmap before deleting the DIB made in `draw`.
            unsafe {
                SelectObject(self.dc, old);
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
            }
        }
    }

    /// `layout` drawn black on white with grayscale anti-aliasing at `origin` in a `w` × `h` picture: its grey pixels.
    fn draw(&mut self, w: i32, h: i32, layout: &IDWriteTextLayout, origin: (f32, f32),width_scale:f32) -> windows::core::Result<Vec<u8>> {
        if self.dib.as_ref().is_none_or(|d| d.3 != (w, h)) {
            self.release();
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            // SAFETY: a top-down 32-bit DIB for our memory DC; `bits` points at its pixels while it lives.
            let bitmap = unsafe { CreateDIBSection(Some(self.dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)? };
            if bits.is_null() {
                // SAFETY: the DIB was just created and is not selected anywhere.
                let _ = unsafe { DeleteObject(HGDIOBJ(bitmap.0)) };
                return Err(windows::core::Error::from_thread());
            }
            // SAFETY: selects our DIB into our memory DC; the old object is kept to restore.
            let old = unsafe { SelectObject(self.dc, HGDIOBJ(bitmap.0)) };
            self.dib = Some((bitmap, old, bits, (w, h)));
        }
        let bits = self.dib.as_ref().map(|d| d.2).unwrap_or(std::ptr::null_mut());
        let area = RECT { left: 0, top: 0, right: w, bottom: h };
        // SAFETY: the DC holds a DIB of exactly `area`; the brush lives through EndDraw; the pixels are read after
        // GdiFlush while the DIB is selected and alive, exactly w * h 32-bit pixels.
        unsafe {
            self.rt.BindDC(self.dc, &area)?;
            let black = self.rt.CreateSolidColorBrush(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }, None)?;
            self.rt.BeginDraw();
            self.rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            self.rt.Clear(Some(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }));
            super::surface::draw_text_scaled(&self.rt,layout,origin,&black,width_scale);
            self.rt.EndDraw(None, None)?;
            let _ = GdiFlush();
            let bgra = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
            Ok(pixel::gray_from_bgra(bgra))
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        self.release();
        // SAFETY: the memory DC was created in `new` and is deleted once.
        let _ = unsafe { DeleteDC(self.dc) };
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Key {
    field_id: u64,
    field: Rect,
    caret_y: i32,
    caret_h: i32,
    family: String,
    reported_family: String,
    guessed: bool,
    dpi: u32,
    weight: u16,
    italic: bool,
    /// The font size in tenths of a pixel.
    size: i32,
    /// The provider's declared size, independently of prefix-width estimation.
    stated_size: i32,
    range: FitRange,
}

impl Key {
    fn for_request(request: &Request, face: &Face, range: FitRange) -> Option<Self> {
        let caret = request.caret?;
        let font = request.font.as_ref()?;
        Some(Self {
            field_id: request.field_id, field: request.field, caret_y: caret.y, caret_h: caret.h,
            family: face.family.clone(), reported_family: font.family.clone(), guessed: font.guessed,
            dpi: request.dpi, weight: face.weight, italic: face.italic,
            size: (face.size_px * 10.0).round() as i32,
            stated_size: (font.size_pt * 1000.0).round() as i32, range,
        })
    }

    /// Editors grow either upwards or downwards. Font metrics can survive that
    /// growth while one vertical edge, the width and stated font remain fixed.
    /// The baseline cache still requires the exact field and caret row.
    fn same_font_scope(&self, other: &Key) -> bool {
        self.same_font_source(other) && self.field.x == other.field.x && self.field.w == other.field.w
            && (self.field.y == other.field.y || geometry::bottom(self.field) == geometry::bottom(other.field))
    }

    fn same_font_source(&self, other: &Key) -> bool {
        self.field_id != 0 && self.field_id == other.field_id
            && self.caret_h == other.caret_h && self.family == other.family
            && self.reported_family == other.reported_family && self.guessed == other.guessed
            && self.dpi == other.dpi && self.weight == other.weight && self.italic == other.italic
            && self.stated_size == other.stated_size && self.range == other.range
    }

    fn reflow_from(&self, old: &Key) -> bool {
        self.same_font_source(old) && scope::grew_to_later_row(
            old.field, old.caret_y, self.field, self.caret_y, self.caret_h,
        )
    }
}

#[derive(Debug, Clone)]
struct Entry {
    outcome: Outcome,
    chars: usize,
    at: Instant,
}

/// A kept fit is used again at `now` for a line of `chars` characters: while it is younger than [`REUSE`], and when it
/// was reliable or the line has not grown by [`RETRY_CHARS`] since.
fn reusable(e: &Entry, chars: usize, now: Instant) -> bool {
    now.saturating_duration_since(e.at) < REUSE && (e.outcome.reliable || chars < e.chars + RETRY_CHARS)
}

/// Only a computed fit is kept. «Nothing to fit» (no ink yet in the strip, or none drawn) is measured again on the next
/// frame, as when it was an error: kept, it held a required fit in the panel for [`RETRY_CHARS`] characters.
fn keepable(out: &Outcome) -> bool {
    out.fit.is_some()
}

/// The fits of the lines lately shown, and the canvas the text is drawn on.
pub(crate) struct Fitter {
    canvas: Option<Canvas>,
    cache: Vec<(Key, Entry)>,
    #[cfg(test)]
    capture: Option<Box<dyn FnMut(&CapturePlan) -> windows::core::Result<writepilot_screen::Frame>>>,
}

/// The short row passed its font and geometry checks, but the renderer's
/// own earlier pane intersects the sampling strip.
pub(super) struct MaskedShortRow<'a>(pub(super) &'a CapturePlan);

/// `r` moved down by `dy`.
fn moved(r: Rect, dy: i32) -> Rect {
    Rect { y: r.y + dy, ..r }
}

impl Fitter {
    pub fn new() -> Fitter {
        Fitter { canvas: None, cache: Vec::new(), #[cfg(test)] capture: None }
    }

    fn capture(&mut self, plan: &CapturePlan) -> windows::core::Result<writepilot_screen::Frame> {
        #[cfg(test)]
        if let Some(capture) = self.capture.as_mut() { return capture(plan); }
        writepilot_screen::capture(plan)
    }

    #[cfg(test)]
    fn apply(&mut self, fonts: &mut Fonts, request: Request, own: &[Rect]) -> (Request, Option<Outcome>) {
        self.apply_with_short_row_capture(fonts, request, own, |_| Err("the short source row is masked".into()))
    }

    /// The request as it is drawn: with a reliable fit its caret's rectangles moved by the fitted shift; with a fit
    /// required and none reliable, in the panel in the system font. The outcome for the frame; `None` when no fit was
    /// asked for.
    /// `own`: where the hint is still painted on the screen (masked in the strip).
    pub(super) fn apply_with_short_row_capture(
        &mut self, fonts: &mut Fonts, mut request: Request, own: &[Rect],
        capture_short_row: impl FnOnce(MaskedShortRow<'_>) -> Result<writepilot_screen::Frame, String>,
    ) -> (Request, Option<Outcome>) {
        let prepared=(|| {
            let face=fonts.request_face(&request).map_err(|e|format!("font: {}",e.message()))?;
            let substituted=fonts.substituted(&face).map_err(|e|format!("font resolution: {}",e.message()))?;
            Ok::<_,String>((face,substituted))
        })();
        let Some(asked)=request.pixel_fit else {
            if prepared.as_ref().is_ok_and(|(_,substituted)|*substituted) {
                request.font=None;request.placement=Placement::Mirror;
                return (request,Some(Outcome{to_panel:true,skipped:Some("substitute font needs permitted pixel calibration".into()),..Default::default()}));
            }
            return (request,None);
        };
        let required=asked.required || prepared.as_ref().is_ok_and(|(_,substituted)|*substituted);
        let known = prepared.as_ref().ok().and_then(|(face, _)| Key::for_request(&request, face, asked.range))
            .and_then(|key| self.calibration(&key));
        let measured = prepared.and_then(|(face, substituted)|
            self.measure(fonts, &request, asked.range, own, face, substituted, capture_short_row));
        let mut out = measured.unwrap_or_else(|why| Outcome { skipped: Some(why), ..Outcome::default() });
        if !out.reliable && let Some((size, width)) = known {
            // Without a reliable fresh baseline, preserve only the same field's
            // measured font pair for the safe mirror panel.
            out.font_size_px = Some(size);
            out.font_width_scale = width;
        }
        if out.reliable && out.applied != 0 {
            let dy = out.applied;
            request.caret = request.caret.map(|c| moved(c, dy));
            request.line = request.line.map(|l| moved(l, dy));
            request.line_before = request.line_before.map(|(r, t)| (moved(r, dy), t));
        }
        if required && !out.reliable {
            if out.font_size_px.is_none() { request.font = None; }
            request.placement = Placement::Mirror;
            out.to_panel = true;
        }
        (request, Some(out))
    }

    fn calibration(&self, key: &Key) -> Option<(f32, Option<f32>)> {
        if key.field_id == 0 { return None; }
        self.cache.iter().rev().find_map(|(old, entry)| {
            (key.same_font_scope(old) && entry.outcome.reliable)
                .then_some(entry.outcome.font_size_px).flatten()
                .map(|size| (size, entry.outcome.font_width_scale))
        })
    }

    /// A wider, taller editor invalidates ordinary cache positions. Try only the
    /// latest reliable font from this field, and only as a candidate for fresh
    /// validation of the current row. Do not search past a conflicting fit.
    fn reflow_calibration(&self, key: &Key) -> Option<(f32, Option<f32>)> {
        let (old, entry) = self.cache.iter().rev().find(|(old, entry)| {
            old.field_id == key.field_id && entry.outcome.reliable
        })?;
        key.reflow_from(old).then_some((
            entry.outcome.font_size_px?,
            entry.outcome.font_width_scale,
        ))
    }

    /// The face to fit, the horizontal em its text is drawn with (`None`: not measured) and the proven glyph size.
    /// `width_measured`: `face`'s size was fitted to the width of the text before the caret.
    fn fit_face(&self, key: &Key, face: Face, guessed_size: bool, width_measured: bool) -> (Face, Option<f32>, Option<f32>) {
        let known = guessed_size.then(|| self.calibration(key)).flatten();
        let known_size = known.map(|(size, _)| size);
        // Height and width were measured together. A different short prefix
        // must not substitute its noisy nominal width into that proven pair.
        // A size taken from the stated points or the caret's height is no width
        // at all: it neither anchors a width nor freezes one.
        let width_anchor = known.and_then(|(size, width)| width.map(|scale| size * scale))
            .or(width_measured.then_some(face.size_px));
        let face = Face { size_px: known_size.unwrap_or(face.size_px), ..face };
        (face, width_anchor, known_size)
    }

    fn measure(
        &mut self, fonts: &mut Fonts, request: &Request, range: FitRange, own: &[Rect], face: Face, substituted: bool,
        capture_short_row: impl FnOnce(MaskedShortRow<'_>) -> Result<writepilot_screen::Frame, String>,
    ) -> Result<Outcome, String> {
        let (Some(caret), Some(_), Some(before)) = (request.caret, request.font.as_ref(), request.line_before.as_ref()) else {
            return Err("no caret, font or text before the caret".into());
        };
        let chars = before.1.chars().filter(|c| !c.is_whitespace()).count();
        let alphabetic = before.1.chars().filter(|c| !c.is_whitespace()).all(char::is_alphabetic);
        let source_row = scope::current_line(request.line, before.0, caret, request.field);
        if substituted && source_row.is_none() {
            return Err("a substituted font needs a proven visual prefix row".into());
        }
        let key = Key::for_request(request, &face, range).expect("caret checked above");
        let known = self.calibration(&key);
        // On reflow even three letters are too small a sample for a new font
        // calibration. Validate the prior pair against this row or fall back.
        let reflow = if known.is_none() && alphabetic && (2..=3).contains(&chars)
            && !before.1.contains(['\r', '\n'])
        {
            self.reflow_calibration(&key)
        } else {
            None
        };
        let short = chars < MIN_CHARS || reflow.is_some();
        if short && (chars < 2 || !alphabetic) {
            return Err(format!("{chars} characters before the caret"));
        }
        let short_pair = if short {
            if source_row.is_none() { return Err("a short baseline needs a proven visual prefix row".into()); }
            // An installed font has implicit unit width; a substitute needs an
            // explicitly measured width. Neither can borrow a baseline.
            let (size, width) = known.or(reflow)
                .and_then(|(size, width)| Some((size, width.or((!substituted).then_some(1.0))?)))
                .filter(|(size, width)| size.is_finite() && *size > 0.0 && width.is_finite() && *width > 0.0)
                .ok_or("a short baseline needs a calibrated font pair")?;
            if reflow.is_some() {
                let candidate = Face { size_px: size, ..face.clone() };
                let prefix = fonts.lay_scaled(&before.1, &candidate, None, width)
                    .map_err(|e| format!("reflow prefix layout: {}", e.message()))?.text;
                if prefix.lines != 1 || !scope::agrees_with_prefix_width(prefix.width, before.0.w) {
                    return Err("reflow prefix width does not confirm the measured font".into());
                }
            }
            Some((size, width))
        } else { None };
        let now = Instant::now();
        if !short && request.field_id != 0 && let Some((_, e)) = self.cache.iter().find(|(k, _)| *k == key)
            && reusable(e, chars, now)
        {
            return Ok(Outcome { cached: true, ms: 0.0, ..e.outcome.clone() });
        }
        let started = now;
        let guessed_size = substituted || (range == FitRange::Field && request.font.as_ref().is_some_and(|font| font.guessed));
        let width_measured = !substituted || fonts.width_measured();
        let (face, width_anchor, known_size) = match short_pair {
            Some((size, width)) => (Face { size_px: size, ..face }, Some(size * width), Some(size)),
            None => self.fit_face(&key, face, guessed_size, width_measured),
        };
        let row = if substituted || short { source_row } else { known_size.and(source_row) };
        // The font was proved on another line of this field. A short wrapped row
        // must freshly fit its baseline, not recalibrate that font or compete with
        // similar profiles on other visual rows. Unknown/stale geometry keeps the full search.
        let mut out = self.fit(fonts, &before.1, face, caret, before.0, request.field, own, range,
            !short && guessed_size && (known_size.is_none() || row.is_none()), row, substituted, width_anchor, short, capture_short_row)?;
        if out.reliable && row.is_some() && let Some(size)=known_size { out.font_size_px = Some(size); }
        if out.reliable && let Some((_, width)) = short_pair { out.font_width_scale = Some(width); }
        out.ms = started.elapsed().as_secs_f64() * 1000.0;
        // A short row supplies only this frame's baseline. Keep the font proof
        // and normal long-row cache unchanged; the next short frame remeasures.
        if !short {
            self.cache.retain(|(k, _)| *k != key);
            if request.field_id != 0 && keepable(&out) {
                if self.cache.len() >= CACHE {
                    self.cache.remove(0);
                }
                self.cache.push((key, Entry { outcome: out.clone(), chars, at: now }));
            }
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)] // the drawn text, its font and the field's rectangles, each separate
    fn fit(
        &mut self,
        fonts: &mut Fonts,
        text: &str,
        mut face: Face,
        caret: Rect,
        before: Rect,
        field: Rect,
        own: &[Rect],
        range: FitRange,
        calibrate_size: bool,
        row: Option<Rect>,
        substituted: bool,
        width_anchor: Option<f32>,
        short: bool,
        capture_short_row: impl FnOnce(MaskedShortRow<'_>) -> Result<writepilot_screen::Frame, String>,
    ) -> Result<Outcome, String> {
        let initial = fonts.lay(text, &face, None).map_err(|e| format!("text layout: {}", e.message()))?;
        let line = initial.line;
        let predicted = geometry::baseline(caret, line);
        let (ascent, descent) = (line.ascent.round() as i32, (line.line - line.ascent).round() as i32);
        // every shift that keeps the drawn line inside the strip
        let pixel::Strip { x0, x1, y0, y1, shifts, mut masks } = pixel::strip_with_visual_row(caret,before,field,own,predicted,ascent,descent,line.line,range,if substituted || short {row}else{None})?;
        let masked_short_row = short && row.is_some_and(|row| masks.iter().any(|mask|
            mask.y < row.y + row.h - y0 && mask.y + mask.h > row.y - y0));
        let (w, h) = (x1 - x0, y1 - y0);
        let plan = CapturePlan { area: ScreenRect { x: x0, y: y0, w, h }, masks: Vec::new(), scale: 1 };
        let shot = if masked_short_row {
            let shot = capture_short_row(MaskedShortRow(&plan))?;
            masks.clear(); // The complete strip was captured without the renderer's own pane.
            shot
        } else {
            self.capture(&plan).map_err(|e| format!("capture: {}", e.message()))?
        };
        if short && (shot.width != w || shot.height != h
            || (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4)).is_none_or(|n| shot.bgra.len() != n)) {
            return Err("capture does not contain the complete short source row".into());
        }
        let long_run = (LONG_RUN_EM * if substituted || short {width_anchor.unwrap_or(face.size_px)}else{face.size_px}).round() as usize;
        let screen = pixel::profile_masked(&pixel::gray_from_bgra(&shot.bgra), shot.width as usize, shot.height as usize, long_run, &masks);
        if self.canvas.is_none() {
            self.canvas = Some(Canvas::new().map_err(|e| format!("canvas: {}", e.message()))?);
        }
        let canvas = self.canvas.as_mut().expect("just made");
        let background = Some(screen.background);
        let mut best = None;
        // The first pass measures the visible glyph-height ratio; the second draws that
        // size and fits its baseline. A third pass covers whole-pixel raster rounding.
        // All passes reuse one capture, and only the chosen font/baseline is published.
        for pass in 0..if calibrate_size { 3 } else { 1 } {
            let laid = fonts.lay(text, &face, None).map_err(|e| format!("text layout: {}", e.message()))?;
            let line = laid.line;
            let predicted = geometry::baseline(caret, line);
            let top = predicted - line.ascent.round() as i32;
            let bottom = top + line.line.round() as i32;
            // Without a measured width the substitute keeps its own proportions at the fitted glyph height: a
            // guessed horizontal em stretched Gemini's hint by 28/23.
            let measured_scale=if substituted || short {width_anchor.map(|anchor|anchor/face.size_px)}else{None};
            let width_scale=measured_scale.unwrap_or(1.0);
            if !width_scale.is_finite() || width_scale<=0.0 { return Err("invalid calibrated width scale".into()); }
            let drawn = canvas.draw(w, h, &laid.layout, (0.0, (predicted - y0) as f32 - laid.text.baseline),width_scale)
                .map_err(|e| format!("drawing: {}", e.message()))?;
            let reference = pixel::profile_masked(&drawn, w as usize, h as usize,
                (LONG_RUN_EM * face.size_px * width_scale).round() as usize, &masks);
            let shifts = if substituted || short {
                row.and_then(|row|scope::substituted_shifts(&reference.rows,y0,row,line.line))
            } else {
                let shifts=if calibrate_size { (y0-top)..=(y1-bottom) } else { shifts.clone() };
                match row { Some(row)=>scope::shifts_for_line(shifts,&reference.rows,y0,row),None=>Some(shifts) }
            };
            let Some(shifts)=shifts else {
                return Ok(Outcome { skipped:Some("no complete reference ink inside the current visual line".into()),background,..Outcome::default() });
            };
            let fitting = if short { pixel::fit_short } else { pixel::fit };
            let Some(fit) = fitting(&screen.rows, &reference.rows,
                shifts, (line.line * 0.5).round().max(1.0) as i32) else {
                if best.is_some() { break; }
                let why = format!("nothing to fit (ink {:.1} on the screen, {:.1} drawn)", screen.total, reference.total);
                return Ok(Outcome { skipped: Some(why), background, ..Outcome::default() });
            };
            if best.as_ref().is_none_or(|(old, _,_): &(pixel::Fit, f32, Option<f32>)| fit.r2 > old.r2) {
                best = Some((fit, face.size_px,measured_scale));
            }
            if !calibrate_size || pass == 2 { break; }
            let Some((screen_h, reference_h)) = pixel::matched_ink_heights(&screen.rows, &reference.rows, fit.shift) else { break; };
            if screen_h == reference_h { break; }
            face.size_px *= screen_h as f32 / reference_h as f32;
        }
        let (fit, size_px,width_scale) = best.expect("a fit was recorded or the method returned");
        let reliable = fit.reliable(&THRESHOLDS);
        Ok(Outcome { fit: Some(fit), applied: if reliable { fit.pixels() } else { 0 }, reliable, background,
            font_size_px: (calibrate_size && reliable).then_some(size_px),
            font_width_scale:((substituted || short) && reliable).then_some(width_scale).flatten(), ..Outcome::default() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pixel::Fit;

    fn short_row_fixture(fonts: &mut Fonts, fitter: &mut Fitter) -> Request {
        let previous = Request {
            field_id: 901, text: " suggested continuation".into(),
            caret: Some(Rect { x: 410, y: 110, w: 1, h: 40 }),
            field: Rect { x: 100, y: 100, w: 600, h: 140 }, dpi: 144,
            font: Some(crate::FieldFont { family: "__WritePilot_Missing_Short_Row__".into(),
                size_pt: 13.0, weight: 400, italic: false, color: None, guessed: false }),
            placement: Placement::Inline,
            line: Some(Rect { x: 110, y: 110, w: 300, h: 40 }),
            line_before: Some((Rect { x: 110, y: 110, w: 300, h: 40 }, "A sufficiently long previous row".into())),
            line_step: Some(60), pixel_fit: Some(crate::PixelFit { range: FitRange::Line, required: true }),
            free_lines_below: None,
        };
        let face = fonts.request_face(&previous).unwrap();
        assert!(fonts.substituted(&face).unwrap());
        let key = Key::for_request(&previous, &face, FitRange::Line).unwrap();
        fitter.cache.push((key, Entry {
            outcome: Outcome { fit: Some(Fit { shift: -6.0, r2: 1.0, rmse: 0.0, margin: 1.0 }),
                applied: -6, reliable: true, font_size_px: Some(24.0), font_width_scale: Some(0.9), ..Default::default() },
            chars: 27, at: Instant::now(),
        }));
        Request {
            caret: Some(Rect { x: 152, y: 170, w: 1, h: 40 }),
            line: Some(Rect { x: 110, y: 170, w: 42, h: 40 }),
            line_before: Some((Rect { x: 110, y: 170, w: 42, h: 40 }, "do".into())),
            ..previous
        }
    }

    /// A real software DirectWrite rendering stands in for the desktop capture;
    /// the production apply/measure/fit pipeline still draws its own reference.
    fn rendered_short_capture(request: Request, dy: i32, calls: std::rc::Rc<std::cell::Cell<usize>>)
        -> Box<dyn FnMut(&CapturePlan) -> windows::core::Result<writepilot_screen::Frame>> {
        rendered_capture(request, 24.0, 0.9, dy, calls)
    }

    fn rendered_capture(request: Request, size: f32, width: f32, dy: i32, calls: std::rc::Rc<std::cell::Cell<usize>>)
        -> Box<dyn FnMut(&CapturePlan) -> windows::core::Result<writepilot_screen::Frame>> {
        Box::new(move |plan| {
            calls.set(calls.get() + 1);
            let mut fonts = Fonts::new()?;
            let face = Face { size_px: size, ..fonts.request_face(&request)? };
            let laid = fonts.lay(&request.line_before.as_ref().unwrap().1, &face, None)?;
            let baseline = geometry::baseline(request.caret.unwrap(), laid.line);
            let mut canvas = Canvas::new()?;
            let gray = canvas.draw(plan.area.w, plan.area.h, &laid.layout,
                (0.0, (baseline - plan.area.y + dy) as f32 - laid.text.baseline), width)?;
            let bgra = gray.into_iter().flat_map(|g| [g, g, g, 255]).collect();
            Ok(writepilot_screen::Frame { width: plan.area.w, height: plan.area.h, bgra })
        })
    }

    #[test]
    fn observed_composer_reflow_can_freshly_fit_two_and_three_character_rows() {
        let mut fonts = Fonts::new().unwrap();
        let mut fitter = Fitter::new();
        let previous = Request {
            field_id: 6124,
            text: " will explore".into(),
            caret: Some(Rect { x: 952, y: 673, w: 1, h: 21 }),
            field: Rect { x: 763, y: 672, w: 470, h: 24 },
            dpi: 96,
            font: Some(crate::FieldFont {
                family: "Segoe UI".into(), size_pt: 12.0, weight: 400, italic: false,
                color: None, guessed: false,
            }),
            placement: Placement::Inline,
            line: Some(Rect { x: 765, y: 673, w: 187, h: 21 }),
            line_before: Some((Rect { x: 765, y: 673, w: 187, h: 21 },
                "Tomorrow we will discuss".into())),
            line_step: Some(23),
            pixel_fit: Some(crate::PixelFit { range: FitRange::Line, required: true }),
            free_lines_below: None,
        };
        let size = 16.84994;
        let seed = Outcome {
            fit: Some(Fit { shift: -6.0, r2: 1.0, rmse: 0.0, margin: 1.0 }),
            applied: -6, reliable: true, font_size_px: Some(size), font_width_scale: Some(1.0),
            ..Default::default()
        };
        let face = fonts.request_face(&previous).unwrap();
        let key = Key::for_request(&previous, &face, FitRange::Line).unwrap();
        fitter.cache.push((key, Entry { outcome: seed.clone(), chars: 24, at: Instant::now() }));
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let three_glyph_width = fonts.lay("Web", &Face { size_px: size, ..face }, None)
            .unwrap().text.width.round() as i32;
        let cases = [("We", 24, 1), ("We ", 27, -1), ("Web", three_glyph_width, 1)];
        let clean_calls = std::cell::Cell::new(0);
        for (index, (text, width, shift)) in cases.into_iter().enumerate() {
            let row = Rect { x: 721, y: 630, w: width, h: 21 };
            let request = Request {
                field: Rect { x: 719, y: 605, w: 612, h: 48 },
                caret: Some(Rect { x: row.x + row.w, y: row.y, w: 1, h: row.h }),
                line: Some(row),
                line_before: Some((row, text.into())),
                ..previous.clone()
            };
            fitter.capture = Some(rendered_capture(request.clone(), size, 1.0, shift, calls.clone()));
            let mut capture_without_hint = rendered_capture(request.clone(), size, 1.0, shift, calls.clone());
            // At the preceding caret, the old inline pane starts at x=745.
            // Its 2px safety margin begins at x=743, inside the new strip ending at x=746.
            let old_inline = Rect { x: 745, y: 629, w: 232, h: 25 };
            let own = if index == 1 { std::slice::from_ref(&old_inline) } else { &[] };
            let (draw, result) = fitter.apply_with_short_row_capture(&mut fonts, request.clone(), own, |MaskedShortRow(plan)| {
                assert_eq!((plan.area.x, plan.area.w), (721, 25));
                clean_calls.set(clean_calls.get() + 1);
                capture_without_hint(plan).map_err(|error| format!("fixture capture: {error}"))
            });
            let result = result.unwrap();
            assert_eq!(calls.get(), index + 1, "the observed field resize lost the font pair: {result:?}");
            assert_eq!(clean_calls.get(), usize::from(index >= 1));
            assert!(result.reliable && !result.cached && !result.to_panel, "{result:?}");
            assert_eq!((result.font_size_px, result.font_width_scale), (Some(size), Some(1.0)));
            assert_eq!(result.applied, shift);
            assert_eq!(draw.placement, Placement::Inline);
            assert_eq!(draw.caret, request.caret.map(|caret| moved(caret, shift)));
            assert_eq!(fitter.cache.len(), 1);
            assert_eq!(fitter.cache[0].1.outcome, seed);
            if index == 1 {
                let covers_ink = Rect { x: 732, ..old_inline };
                let (draw, rejected) = fitter.apply_with_short_row_capture(
                    &mut fonts, request.clone(), &[covers_ink], |_| Err("capture exclusion denied".into()));
                let rejected = rejected.unwrap();
                assert_eq!(draw.placement, Placement::Mirror);
                assert_eq!(rejected.skipped.as_deref(), Some("capture exclusion denied"));
                assert!(!rejected.reliable && !rejected.cached && rejected.font_size_px.is_none());
                assert_eq!(calls.get(), index + 1, "never fall back to a capture contaminated by the visible pane");
            }
            let mut different_scale = request.clone();
            let wider = Rect { w: row.w + 8, ..row };
            different_scale.line = Some(wider);
            different_scale.line_before.as_mut().unwrap().0 = wider;
            different_scale.caret.as_mut().unwrap().x += 8;
            let (draw, rejected) = fitter.apply(&mut fonts, different_scale, &[]);
            let rejected = rejected.unwrap();
            assert_eq!(calls.get(), index + 1, "unconfirmed glyph advance cannot use the old font");
            assert_eq!(draw.placement, Placement::Mirror);
            assert_eq!(rejected.font_size_px, None);
            assert_eq!(rejected.applied, 0);
        }
    }

    #[test]
    fn installed_guessed_font_keeps_unit_width_when_fitting_a_new_two_letter_row() {
        let mut fonts = Fonts::new().unwrap();
        let mut fitter = Fitter::new();
        let previous = Request {
            field_id: 902, text: " suggested continuation".into(),
            caret: Some(Rect { x: 410, y: 110, w: 1, h: 40 }),
            field: Rect { x: 100, y: 100, w: 600, h: 140 }, dpi: 144,
            font: Some(crate::FieldFont { family: "Segoe UI".into(),
                size_pt: 13.0, weight: 400, italic: false, color: None, guessed: true }),
            placement: Placement::Inline,
            line: Some(Rect { x: 110, y: 110, w: 300, h: 40 }),
            line_before: Some((Rect { x: 110, y: 110, w: 300, h: 40 }, "A sufficiently long previous row".into())),
            line_step: Some(60), pixel_fit: Some(crate::PixelFit { range: FitRange::Field, required: true }),
            free_lines_below: None,
        };
        let face = fonts.request_face(&previous).unwrap();
        assert!(!fonts.substituted(&face).unwrap(), "exercise an installed family, not the substitute path");
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        fitter.capture = Some(rendered_capture(previous.clone(), face.size_px, 1.0, 3, calls.clone()));
        let (_, calibration) = fitter.apply(&mut fonts, previous.clone(), &[]);
        let calibration = calibration.unwrap();
        assert_eq!(calls.get(), 1);
        assert!(calibration.reliable, "the real normal fit must establish the font: {calibration:?}");
        let size = calibration.font_size_px.expect("normal guessed-font calibration measured the size");
        assert_eq!(calibration.font_width_scale, None, "an installed font's normal rendering uses implicit unit width");
        assert_eq!(fitter.cache.len(), 1);
        assert_eq!(fitter.cache[0].1.outcome.font_width_scale, None);

        let request = Request {
            caret: Some(Rect { x: 152, y: 170, w: 1, h: 40 }),
            line: Some(Rect { x: 110, y: 170, w: 42, h: 40 }),
            line_before: Some((Rect { x: 110, y: 170, w: 42, h: 40 }, "do".into())),
            ..previous
        };
        fitter.capture = Some(rendered_capture(request.clone(), size, 1.0, -2, calls.clone()));
        let (draw, outcome) = fitter.apply(&mut fonts, request.clone(), &[]);
        let outcome = outcome.unwrap();
        assert_eq!(calls.get(), 2, "the proven installed font permits one fresh short-row capture");
        assert!(outcome.reliable && !outcome.cached && !outcome.to_panel, "{outcome:?}");
        assert_eq!(outcome.applied, -2);
        assert_eq!(outcome.font_size_px, Some(size));
        assert_eq!(outcome.font_width_scale.unwrap_or(1.0), 1.0);
        assert_eq!(draw.placement, Placement::Inline);
        assert_eq!(draw.caret, request.caret.map(|caret| moved(caret, -2)));
        assert_eq!(fitter.cache.len(), 1, "a short row does not recalibrate or replace the normal font proof");
        assert_eq!(fitter.cache[0].1.outcome, calibration);

        // Without a fresh row measurement the ordinary fallback carries the
        // installed font's implicit unit width through to the renderer.
        let (mirror, fallback) = fitter.apply(&mut fonts, Request { line_before: None, ..request }, &[]);
        let fallback = fallback.unwrap();
        assert_eq!(mirror.placement, Placement::Mirror);
        assert!(!fallback.reliable && fallback.to_panel);
        assert_eq!((fallback.font_size_px, fallback.font_width_scale), (Some(size), None));
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn an_unmeasured_substitute_width_does_not_gain_short_baseline_authority() {
        let mut fonts = Fonts::new().unwrap();
        let mut fitter = Fitter::new();
        let request = short_row_fixture(&mut fonts, &mut fitter);
        fitter.cache[0].1.outcome.font_width_scale = None;
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        fitter.capture = Some(rendered_short_capture(request.clone(), 3, calls.clone()));
        let (draw, outcome) = fitter.apply(&mut fonts, request.clone(), &[]);
        let outcome = outcome.unwrap();
        assert_eq!(calls.get(), 0, "implicit unit width belongs only to the installed-family path");
        assert!(!outcome.reliable && outcome.to_panel && !outcome.cached);
        assert_eq!(draw.placement, Placement::Mirror);
        assert_eq!(draw.caret, request.caret);
        assert_eq!(fitter.cache.len(), 1);
        assert_eq!(fitter.cache[0].1.outcome.font_width_scale, None);
    }

    /// A Gemini field (216 DPI, «Google Sans Flex SuperCondensed» 13 pt, caret 41 px):
    /// the first fit came from a prefix too narrow for a width fit, so the size it started from was the stated
    /// 39 px; the glyph height fitted to 32.04 px and 39 / 32.04 = 28/23 was published and kept for the field as a
    /// measured width. Every later hint, inline and in the panel, was stretched by 1.217. Here the source text is the
    /// substitute itself at 32 px and 0.96 of its width, drawn by DirectWrite in place of the screen.
    #[test]
    fn an_unmeasured_substitute_width_neither_stretches_nor_freezes_the_hint_or_its_panel() {
        let (size, width) = (32.0f32, 0.96f32);
        let hint = " улировки, чтобы текст был более понятным";
        let mut fonts = Fonts::new().unwrap();
        let mut fitter = Fitter::new();
        let base = Request {
            field_id: 977, text: hint.into(), caret: None,
            field: Rect { x: 100, y: 100, w: 1200, h: 60 }, dpi: 216,
            font: Some(crate::FieldFont { family: "__WritePilot_Missing_Gemini_Like__".into(),
                size_pt: 13.0, weight: 400, italic: false, color: None, guessed: false }),
            placement: Placement::Inline, line: None, line_before: None, line_step: None,
            pixel_fit: Some(crate::PixelFit { range: FitRange::Line, required: true }),
            free_lines_below: None,
        };
        let source = |fonts: &mut Fonts, text: &str| {
            let face = Face { size_px: size, ..fonts.request_face(&base).unwrap() };
            fonts.lay(text, &face, None).unwrap().text.width * width
        };
        let at = |fonts: &mut Fonts, prefix: &str| {
            let row = Rect { x: 110, y: 110, w: source(fonts, prefix).round() as i32, h: 41 };
            Request { caret: Some(Rect { x: row.x + row.w, y: row.y, w: 1, h: row.h }), line: Some(row),
                line_before: Some((row, prefix.into())), ..base.clone() }
        };
        // The drawn width of `text` against the source's, for the size and width scale an outcome gives.
        let ratio = |fonts: &mut Fonts, out: &Outcome, text: &str| {
            let face = Face { size_px: out.font_size_px.unwrap(), ..fonts.request_face(&base).unwrap() };
            let drawn = fonts.lay_scaled(text, &face, None, out.font_width_scale.unwrap_or(1.0)).unwrap().text.width;
            drawn / source(fonts, text)
        };
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));

        // Five letters narrower than three stated ems: no width fit, the stated 39 px stands.
        let first = at(&mut fonts, "Улучш");
        let face = fonts.request_face(&first).unwrap();
        assert!(fonts.substituted(&face).unwrap() && !fonts.width_measured(), "{face:?}");
        assert_eq!(face.size_px, 39.0, "the stated 13 pt at 216 DPI, as in the field's log");
        fitter.capture = Some(rendered_capture(first.clone(), size, width, 0, calls.clone()));
        let (draw, out) = fitter.apply(&mut fonts, first.clone(), &[]);
        let out = out.unwrap();
        assert_eq!(calls.get(), 1);
        assert!(out.reliable && !out.to_panel, "{out:?}");
        assert_eq!(draw.placement, Placement::Inline);
        let fitted = out.font_size_px.expect("glyph height fitted");
        assert!((fitted - size).abs() <= 1.5, "fitted glyph size {fitted}");
        assert_eq!(out.font_width_scale, None, "a stated size is no measured width: {out:?}");
        assert!(ratio(&mut fonts, &out, hint) < 1.12, "the hint is stretched: {out:?}");
        // The panel shown from that field's font carries no guessed stretch either.
        let (panel, kept) = fitter.apply(&mut fonts, Request { line_before: None, ..first.clone() }, &[]);
        let kept = kept.unwrap();
        assert_eq!(panel.placement, Placement::Mirror);
        assert_eq!((kept.font_size_px, kept.font_width_scale), (Some(fitted), None));
        assert!(ratio(&mut fonts, &kept, geometry::mirror_text(hint)) < 1.12, "the panel is stretched: {kept:?}");

        // A prefix wide enough for a width fit measures the advance; the proven height stays.
        let second = at(&mut fonts, "Улучши форм");
        fitter.capture = Some(rendered_capture(second.clone(), size, width, 0, calls.clone()));
        let (draw, out) = fitter.apply(&mut fonts, second.clone(), &[]);
        let out = out.unwrap();
        assert_eq!(calls.get(), 2);
        assert!(fonts.width_measured());
        assert!(out.reliable && !out.to_panel, "{out:?}");
        assert_eq!(draw.placement, Placement::Inline);
        assert_eq!(out.font_size_px, Some(fitted));
        let prefix = ratio(&mut fonts, &out, "Улучши форм");
        assert!((prefix - 1.0).abs() < 0.02, "prefix drawn at {prefix} of the source width: {out:?}");
        assert!((ratio(&mut fonts, &out, hint) - 1.0).abs() < 0.03, "hint pitch differs from the source: {out:?}");
        let (panel, kept) = fitter.apply(&mut fonts, Request { line_before: None, ..second }, &[]);
        let kept = kept.unwrap();
        assert_eq!(panel.placement, Placement::Mirror);
        assert_eq!((kept.font_size_px, kept.font_width_scale), (out.font_size_px, out.font_width_scale));
        assert!((ratio(&mut fonts, &kept, geometry::mirror_text(hint)) - 1.0).abs() < 0.03,
            "the panel draws the same measured scale: {kept:?}");
    }

    #[test]
    fn two_letters_with_a_proven_font_freshly_fit_their_own_baseline_inline() {
        let mut fonts = Fonts::new().unwrap();
        let mut fitter = Fitter::new();
        let request = short_row_fixture(&mut fonts, &mut fitter);
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        fitter.capture = Some(rendered_short_capture(request.clone(), 3, calls.clone()));
        let (draw, outcome) = fitter.apply(&mut fonts, request.clone(), &[]);
        let outcome = outcome.unwrap();
        assert_eq!(calls.get(), 1, "short baseline must use one fresh capture, not return before measurement");
        assert!(!outcome.cached);
        assert!(outcome.reliable && !outcome.to_panel, "{outcome:?}");
        assert_eq!(outcome.applied, 3, "a previous row's -6px fit has no baseline authority here");
        assert_eq!(outcome.font_size_px, Some(24.0));
        assert_eq!(outcome.font_width_scale, Some(0.9));
        assert_eq!(draw.placement, Placement::Inline);
        assert_eq!(draw.caret, request.caret.map(|caret| moved(caret, 3)));
        let face = Face { size_px: 24.0, ..fonts.request_face(&request).unwrap() };
        let hint = fonts.lay(&draw.text, &face, None).unwrap();
        assert!(hint.text.width * 0.9 < (geometry::right(draw.field) - draw.caret.unwrap().x) as f32,
            "the synthetic hint has room on this same row");
        // Even the exact current-row cache cannot supply a two-glyph baseline.
        let face = fonts.request_face(&request).unwrap();
        let key = Key::for_request(&request, &face, FitRange::Line).unwrap();
        fitter.cache.push((key, Entry { outcome, chars: 20, at: Instant::now() }));
        fitter.capture = Some(rendered_short_capture(request.clone(), -2, calls.clone()));
        let (draw, outcome) = fitter.apply(&mut fonts, request.clone(), &[]);
        let outcome = outcome.unwrap();
        assert_eq!(calls.get(), 2, "each short-row fit takes exactly one fresh capture");
        assert!(outcome.reliable && !outcome.cached, "{outcome:?}");
        assert_eq!(outcome.applied, -2, "do not reuse the same row's previous +3px baseline");
        assert_eq!((outcome.font_size_px, outcome.font_width_scale), (Some(24.0), Some(0.9)));
        assert_eq!(draw.placement, Placement::Inline);
        assert_eq!(draw.caret, request.caret.map(|caret| moved(caret, -2)));
    }

    #[test]
    fn short_baselines_require_the_same_font_pair_row_and_positioning_consent() {
        for change in 0..11 {
            let mut fonts = Fonts::new().unwrap();
            let mut fitter = Fitter::new();
            let mut request = short_row_fixture(&mut fonts, &mut fitter);
            match change {
                0 => fitter.cache.clear(),
                1 => request.line = None,
                2 => request.field_id += 1,
                3 => request.dpi = 192,
                4 => request.field.w += 1,
                5 => request.pixel_fit = None,
                6 => request.line_before.as_mut().unwrap().1.clear(),
                7 => request.line_before.as_mut().unwrap().1 = "  ".into(),
                8 => request.line_before.as_mut().unwrap().1 = "..".into(),
                9 => request.line_before.as_mut().unwrap().1 = "d".into(),
                _ => request.line.as_mut().unwrap().y += 1,
            }
            let entries = fitter.cache.len();
            let calls = std::rc::Rc::new(std::cell::Cell::new(0));
            fitter.capture = Some(rendered_short_capture(request.clone(), 3, calls.clone()));
            let (draw, outcome) = fitter.apply(&mut fonts, request.clone(), &[]);
            let outcome = outcome.unwrap();
            assert_eq!(calls.get(), 0, "unproved short row must not be measured: case {change}");
            assert_eq!(draw.placement, Placement::Mirror, "case {change}: {outcome:?}");
            assert!(!outcome.reliable && outcome.to_panel && !outcome.cached);
            assert_eq!(draw.caret, request.caret);
            assert_eq!(fitter.cache.len(), entries, "rejection cannot recalibrate a font");
            if let Some((_, entry)) = fitter.cache.first() {
                assert_eq!((entry.outcome.font_size_px, entry.outcome.font_width_scale), (Some(24.0), Some(0.9)));
                assert_eq!(entry.outcome.applied, -6);
            }
        }
    }

    #[test]
    fn a_short_row_with_empty_clipped_masked_or_ambiguous_pixels_stays_in_the_safe_panel() {
        for bad_capture in 0..4 {
            let mut fonts = Fonts::new().unwrap();
            let mut fitter = Fitter::new();
            let request = short_row_fixture(&mut fonts, &mut fitter);
            let calls = std::rc::Rc::new(std::cell::Cell::new(0));
            let mut capture = rendered_short_capture(request.clone(), 3, calls.clone());
            fitter.capture = Some(Box::new(move |plan| {
                let mut frame = capture(plan)?;
                match bad_capture {
                    0 => frame.bgra.fill(255),
                    1 => {
                        frame.height -= 1;
                        frame.bgra.truncate((frame.width * frame.height * 4) as usize);
                    }
                    3 => {
                        // Repeated nearby ink bands give several competing maxima.
                        frame.bgra.fill(255);
                        for y in 0..frame.height {
                            let gray = match y % 8 { 0 | 2 => 127, 1 => 0, _ => 255 };
                            for x in 4..7 {
                                let index = ((y * frame.width + x) * 4) as usize;
                                frame.bgra[index..index + 4].copy_from_slice(&[gray, gray, gray, 255]);
                            }
                        }
                    }
                    _ => {},
                }
                Ok(frame)
            }));
            let masks = if bad_capture == 2 { vec![request.field] } else { Vec::new() };
            let (draw, outcome) = fitter.apply(&mut fonts, request.clone(), &masks);
            let outcome = outcome.unwrap();
            assert_eq!(calls.get(), usize::from(bad_capture != 2));
            assert_eq!(draw.placement, Placement::Mirror, "case {bad_capture}: {outcome:?}");
            assert!(!outcome.reliable && outcome.to_panel && !outcome.cached);
            assert_eq!(draw.caret, request.caret);
            assert_eq!((outcome.font_size_px, outcome.font_width_scale), (Some(24.0), Some(0.9)));
            for (_, entry) in &fitter.cache {
                assert_eq!((entry.outcome.font_size_px, entry.outcome.font_width_scale), (Some(24.0), Some(0.9)));
            }
        }
    }

    // A Gemini log: the composer grows downwards,
    // caret height stays 45px, calibrated glyph size is 37.303967px. A short
    // next row without a capture cannot prove a baseline, but must not reset the font to the
    // unrelated system panel font. Seed the preceding measured row so this
    // test needs neither screen capture nor an interactive desktop.
    #[test]
    fn a_short_new_row_keeps_the_measured_font_in_a_safe_panel() {
        let mut fonts = Fonts::new().unwrap();
        let mut fitter = Fitter::new();
        fitter.capture = Some(Box::new(|_| Err(windows::core::Error::new(
            windows::core::HRESULT(0x80004005u32 as i32), "synthetic capture unavailable"))));
        let previous = Request {
            field_id: 123,
            text: "suggested continuation".into(),
            caret: Some(Rect { x: 2251, y: 1139, w: 1, h: 45 }),
            field: Rect { x: 1346, y: 1088, w: 1258, h: 100 },
            dpi: 216,
            font: Some(crate::FieldFont {
                family: "WritePilot deliberately missing test font".into(),
                size_pt: 13.0, weight: 400, italic: false, color: None, guessed: false,
            }),
            placement: Placement::Inline,
            line: Some(Rect { x: 1346, y: 1139, w: 906, h: 45 }),
            line_before: Some((Rect { x: 1346, y: 1139, w: 906, h: 45 }, "A sufficiently long preceding row".into())),
            line_step: Some(49),
            pixel_fit: Some(crate::PixelFit { range: FitRange::Line, required: false }),
            free_lines_below: None,
        };
        let face = fonts.request_face(&previous).unwrap();
        assert!(fonts.substituted(&face).unwrap());
        fitter.cache.push((Key {
            field_id: 123, field: previous.field, caret_y: 1139, caret_h: 45,
            family: face.family.clone(), reported_family: previous.font.as_ref().unwrap().family.clone(), guessed: false, dpi: 216, weight: 400, italic: false,
            size: (face.size_px * 10.0).round() as i32, stated_size: 13000, range: FitRange::Line,
        }, Entry {
            outcome: Outcome {
                fit: Some(Fit { shift: 0.0, r2: 0.99, rmse: 0.02, margin: 0.99 }),
                reliable: true, font_size_px: Some(37.303967),
                font_width_scale: Some(0.9473684), ..Default::default()
            },
            chars: 27, at: Instant::now(),
        }));
        let mut next = previous.clone();
        next.field.h = 149;
        next.caret = Some(Rect { x: 1401, y: 1189, w: 1, h: 45 });
        let row = Rect { x: 1346, y: 1189, w: 56, h: 45 };
        next.line = Some(row);
        next.line_before = Some((row, "мы".into()));
        let (draw, outcome) = fitter.apply(&mut fonts, next.clone(), &[]);
        let outcome = outcome.unwrap();
        assert_eq!(outcome.font_size_px, Some(37.303967), "short row reset measured glyph height");
        assert_eq!(outcome.font_width_scale, Some(0.9473684));
        assert!(!outcome.reliable, "previous row cannot certify this row's baseline");
        assert!(outcome.to_panel);
        assert_eq!(draw.placement, Placement::Mirror);
        assert_eq!(draw.caret, next.caret, "a previous row's baseline must never move the new caret");
        assert_eq!(draw.font, previous.font, "keep the same face for calibrated size/width");

        let mut three = next.clone();
        three.line_before.as_mut().unwrap().1 = "мым".into();
        let face = fonts.request_face(&three).unwrap();
        let key = Key::for_request(&three, &face, FitRange::Line).unwrap();
        let (calibrated, anchor, _) = fitter.fit_face(&key, face, true, false);
        let anchor = anchor.expect("the proven pair keeps its measured width");
        assert_eq!(calibrated.size_px, 37.303967);
        assert!((anchor / calibrated.size_px - 0.9473684).abs() < 0.00001,
            "the third character must not recalculate the measured width pair: anchor={anchor}");

        let mut empty = next.clone();
        empty.line_before = None;
        let (draw, outcome) = fitter.apply(&mut fonts, empty, &[]);
        assert_eq!(outcome.unwrap().font_size_px, Some(37.303967));
        assert_eq!(draw.placement, Placement::Mirror);

        // Font evidence cannot cross an element, zoom/font change, horizontal
        // resize or a translated field. Nor can it authorize pixel use after
        // the positioning setting was disabled.
        for changed in 0..8 {
            let mut other = next.clone();
            match changed {
                0 => other.field_id += 1,
                1 => other.dpi = 192,
                2 => other.font.as_mut().unwrap().size_pt = 14.0,
                3 => other.caret.as_mut().unwrap().h = 50,
                4 => other.field.w += 1,
                5 => other.field.y += 1,
                6 => other.field_id = 0,
                _ => other.pixel_fit = None,
            }
            let (_, outcome) = fitter.apply(&mut fonts, other, &[]);
            assert!(outcome.as_ref().is_none_or(|out| out.font_size_px.is_none()), "foreign font evidence in case {changed}");
        }
    }

    #[test]
    fn substituted_font_without_capture_uses_mirror_and_known_font_is_unchanged() {
        let mut fonts=Fonts::new().unwrap();let mut fitter=Fitter::new();
        let request=Request{field_id:1,text:"safe hint".into(),caret:Some(Rect{x:200,y:100,w:1,h:45}),
            field:Rect{x:100,y:90,w:500,h:70},dpi:96,
            font:Some(crate::FieldFont{family:"__WritePilot_Missing__".into(),size_pt:13.0,
                weight:400,italic:false,color:None,guessed:false}),
            placement:Placement::Inline,line:None,line_before:None,line_step:None,pixel_fit:None,free_lines_below:None};
        let (out,fit)=fitter.apply(&mut fonts,request.clone(),&[]);
        assert_eq!(out.placement,Placement::Mirror);
        assert!(out.font.is_none() && out.pixel_fit.is_none());
        assert!(fit.unwrap().to_panel);
        let mut known=request;known.font.as_mut().unwrap().family="Segoe UI".into();
        let (out,fit)=fitter.apply(&mut fonts,known.clone(),&[]);
        assert_eq!(out,known);assert!(fit.is_none());
    }

    #[test]
    fn a_growing_composer_keeps_font_scope_but_another_font_does_not() {
        let key = Key { field_id: 1, field: Rect { x: 120, y: 200, w: 650, h: 56 }, caret_y: 208, caret_h: 32,
            family: "Segoe UI".into(), reported_family: "Segoe UI".into(), guessed: false, dpi:216,weight:400,italic:false,size: 258, stated_size: 0, range: FitRange::Field };
        let grown = Key { field: Rect { y: 168, h: 88, ..key.field }, caret_y: 176, ..key.clone() };
        assert!(key.same_font_scope(&grown));
        assert!(key.same_font_scope(&Key { size: 300, ..grown.clone() }), "prefix width is not a declared font change");
        assert!(!key.same_font_scope(&Key { stated_size: 13000, ..grown.clone() }));
        assert!(!key.same_font_scope(&Key { field_id: 2, ..grown.clone() }));
        assert!(!key.same_font_scope(&Key { family: "SF Pro".into(), ..grown.clone() }));
        assert!(!key.same_font_scope(&Key { caret_h: 38, ..grown.clone() }));
        assert!(!key.same_font_scope(&Key { dpi: 144, ..grown.clone() }));
        assert!(!key.same_font_scope(&Key { weight: 700, ..grown.clone() }));
        assert!(!key.same_font_scope(&Key { italic: true, ..grown.clone() }));
        assert!(!key.same_font_scope(&Key { field: Rect { x: 900, ..grown.field }, ..grown.clone() }));
        assert!(!key.same_font_scope(&Key { reported_family: "Another source, Segoe UI".into(), ..grown.clone() }));
        assert!(!key.same_font_scope(&Key { guessed: true, ..grown.clone() }));
        assert!(!key.same_font_scope(&Key { range: FitRange::Line, ..grown }));
    }

    fn entry(reliable: bool, chars: usize, at: Instant) -> Entry {
        Entry { outcome: Outcome { reliable, ..Outcome::default() }, chars, at }
    }

    /// A kept fit (and the background it carries) is captured again after [`REUSE`], even a
    /// reliable one; an unreliable one also after [`RETRY_CHARS`] more characters.
    #[test]
    fn a_kept_fit_is_used_again_only_for_a_while() {
        let t = Instant::now();
        assert!(reusable(&entry(true, 10, t), 10, t + Duration::from_millis(500)));
        assert!(!reusable(&entry(true, 10, t), 10, t + REUSE), "a theme change shows after REUSE");
        assert!(reusable(&entry(false, 10, t), 15, t));
        assert!(!reusable(&entry(false, 10, t), 16, t), "unreliable: tried again with 6 more characters");
    }

    /// «Nothing to fit» is not kept, so a required fit is tried again on the next frame.
    #[test]
    fn nothing_to_fit_is_not_kept() {
        let skipped = Outcome { skipped: Some("nothing to fit".into()), background: Some(250), ..Outcome::default() };
        assert!(!keepable(&skipped));
        let fitted = Outcome { fit: Some(Fit { shift: 0.0, r2: 1.0, rmse: 0.0, margin: 1.0 }), ..Outcome::default() };
        assert!(keepable(&fitted));
    }
}
