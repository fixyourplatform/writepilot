//! DirectWrite: text formats of the field's font with their GDI-compatible line metrics, text layouts, and the
//! measurement the caller needs before choosing the placement.

use crate::{
    FieldFont,
    geometry::{FontLine, TextBox, pt_to_px},
    look::LOOK,
};
use windows::{
    Win32::{
        Graphics::{
            DirectWrite::{
                DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_METRICS, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE,
                DWRITE_FONT_STYLE_ITALIC, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_LINE_METRICS,
                DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory,
                IDWriteFactory, IDWriteFactory5, IDWriteFontCollection, IDWriteFontSetBuilder1, IDWriteTextFormat,
                IDWriteTextLayout, IDWriteTextLayout1, DWRITE_TEXT_RANGE,
            },
            Gdi::LOGFONTW,
        },
        UI::WindowsAndMessaging::{NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS},
    },
    core::{HSTRING, Interface, w},
};

/// The font actually drawn: family, size in pixels, weight, italic.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Face {
    pub family: String,
    pub size_px: f32,
    pub weight: u16,
    pub italic: bool,
}

impl Face {
    pub fn of_field(font: &FieldFont, dpi: u32) -> Face {
        Face { family: font.family.clone(), size_px: pt_to_px(font.size_pt, dpi), weight: font.weight, italic: font.italic }
    }

    /// The system message font at the monitor's DPI (`SystemParametersInfoForDpi`), scaled by `scale`;
    /// `Look::mirror_fallback_family` at `Look::mirror_fallback_size_pt` if the system does not answer.
    pub fn system(dpi: u32, scale: f32) -> Face {
        let mut metrics = NONCLIENTMETRICSW { cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
        // SAFETY: the structure is sized by cbSize and writable for the call.
        let ok = unsafe {
            windows::Win32::UI::HiDpi::SystemParametersInfoForDpi(
                SPI_GETNONCLIENTMETRICS.0,
                metrics.cbSize,
                Some(&mut metrics as *mut _ as *mut _),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0).0,
                dpi,
            )
        }
        .is_ok();
        let font: LOGFONTW = metrics.lfMessageFont;
        let len = font.lfFaceName.iter().position(|&c| c == 0).unwrap_or(font.lfFaceName.len());
        let family = String::from_utf16_lossy(&font.lfFaceName[..len]);
        if !ok || family.is_empty() || font.lfHeight == 0 {
            return Face {
                family: LOOK.mirror_fallback_family.into(),
                size_px: pt_to_px(LOOK.mirror_fallback_size_pt, dpi) * scale,
                weight: 400,
                italic: false,
            };
        }
        Face {
            family,
            size_px: font.lfHeight.unsigned_abs() as f32 * scale,
            weight: if font.lfWeight > 0 { font.lfWeight as u16 } else { 400 },
            italic: font.lfItalic != 0,
        }
    }
}

struct Cached {
    face: Face,
    format: IDWriteTextFormat,
    line: FontLine,
    substituted: bool,
}

pub(crate) struct Fonts {
    dw: IDWriteFactory,
    system: IDWriteFontCollection,
    /// The bundled web fonts (`assets/fonts`), used when the system lacks the field's family.
    bundled: Option<IDWriteFontCollection>,
    cache: Vec<Cached>,
    /// The family of the last face not named by the field, for the geometry log.
    pub last_guess: Option<(String, Option<f32>)>,
    /// Sizes fitted to the text before the caret, kept across a trailing space.
    sizes: crate::line_size::LineSizes,
    field_id: Option<u64>,
    /// Whether the last field face took its size from the width of the field's text before the caret
    /// ([`Fonts::size_of_line`]) rather than from the stated size or the caret's height.
    width_measured: bool,
    /// The field's space advance learned from typed spaces.
    pub spaces: crate::geometry::SpaceAdvance,
}

/// Folder of the bundled fonts: `WRITEPILOT_FONTS` if set (test runs), else `fonts` next to the executable (installer
/// and portable build).
fn bundled_dir() -> Option<std::path::PathBuf> {
    if let Some(dir) = std::env::var_os("WRITEPILOT_FONTS") {
        return Some(dir.into());
    }
    Some(std::env::current_exe().ok()?.parent()?.join("fonts"))
}

/// Every `.ttf`/`.otf` under `dir`, one level of family folders deep.
fn font_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files.extend(font_files(&path));
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("ttf") || e.eq_ignore_ascii_case("otf")) {
            files.push(path);
        }
    }
    files.sort();
    files
}

/// A private DirectWrite collection of the bundled fonts (variable fonts give their named instances); `None` when the
/// folder is missing or empty, or the system lacks IDWriteFactory5 (before Windows 10 1703).
fn bundled_collection(dw: &IDWriteFactory) -> Option<IDWriteFontCollection> {
    let files = font_files(&bundled_dir()?);
    if files.is_empty() {
        return None;
    }
    // SAFETY: COM calls on live objects; paths are live HSTRINGs for the calls.
    unsafe {
        let f5: IDWriteFactory5 = dw.cast().ok()?;
        let builder: IDWriteFontSetBuilder1 = f5.CreateFontSetBuilder().ok()?.cast().ok()?;
        let mut added = 0;
        for path in &files {
            if let Ok(file) = f5.CreateFontFileReference(&HSTRING::from(path.as_os_str()), None)
                && builder.AddFontFile(&file).is_ok()
            {
                added += 1;
            }
        }
        if added == 0 {
            return None;
        }
        let set = builder.CreateFontSet().ok()?;
        f5.CreateFontCollectionFromFontSet(&set).ok()?.cast().ok()
    }
}

/// A laid-out text and what the window needs from it.
pub(crate) struct Laid {
    pub layout: IDWriteTextLayout,
    pub text: TextBox,
    pub line: FontLine,
    /// The field's family is not installed here; `Look::substitute_family` was used.
    pub substituted: bool,
}

fn style(italic: bool) -> DWRITE_FONT_STYLE {
    if italic { DWRITE_FONT_STYLE_ITALIC } else { DWRITE_FONT_STYLE_NORMAL }
}

/// GDI-compatible ascent, ascent+descent and capital height of `face` in `collection`, `None` if the collection lacks the family.
fn line_in(collection: &IDWriteFontCollection, face: &Face) -> windows::core::Result<Option<FontLine>> {
    let family = HSTRING::from(face.family.as_str());
    // SAFETY: the name is a live HSTRING, outputs are valid locals, objects come from the collection.
    unsafe {
        let mut index = 0;
        let mut exists = windows::core::BOOL(0);
        collection.FindFamilyName(&family, &mut index, &mut exists)?;
        if !exists.as_bool() {
            return Ok(None);
        }
        let font = collection.GetFontFamily(index)?.GetFirstMatchingFont(
            DWRITE_FONT_WEIGHT(face.weight as i32),
            DWRITE_FONT_STRETCH_NORMAL,
            style(face.italic),
        )?;
        let mut metrics = DWRITE_FONT_METRICS::default();
        font.CreateFontFace()?.GetGdiCompatibleMetrics(face.size_px, 1.0, None, &mut metrics)?;
        let scale = face.size_px / metrics.designUnitsPerEm as f32;
        Ok(Some(FontLine {
            ascent: metrics.ascent as f32 * scale,
            line: (metrics.ascent as f32 + metrics.descent as f32) * scale,
            cap: metrics.capHeight as f32 * scale,
        }))
    }
}

/// English (or first) names of the families of `collection`.
fn family_names(collection: &IDWriteFontCollection) -> Vec<String> {
    let mut out = Vec::new();
    // SAFETY: COM calls on a live collection; the name buffers are sized by the lengths DirectWrite gives.
    unsafe {
        for i in 0..collection.GetFontFamilyCount() {
            let Ok(family) = collection.GetFontFamily(i) else { continue };
            let Ok(names) = family.GetFamilyNames() else { continue };
            let mut index = 0;
            let mut exists = windows::core::BOOL(0);
            if names.FindLocaleName(windows::core::w!("en-us"), &mut index, &mut exists).is_err() || !exists.as_bool() {
                index = 0;
            }
            let Ok(len) = names.GetStringLength(index) else { continue };
            let mut buf = vec![0u16; len as usize + 1];
            if names.GetString(index, &mut buf).is_ok() {
                out.push(String::from_utf16_lossy(&buf[..len as usize]));
            }
        }
    }
    out
}

/// The families the hint can be drawn in: the bundled ones and those installed in Windows, sorted,
/// without repeats. For the choice of a font per app in the settings.
pub fn font_families() -> Vec<String> {
    let Ok(fonts) = Fonts::new() else { return Vec::new() };
    let mut all = family_names(&fonts.system);
    if let Some(b) = &fonts.bundled {
        all.extend(family_names(b));
    }
    all.retain(|n| !n.is_empty() && !n.starts_with('@'));
    all.sort_by_key(|n| n.to_lowercase());
    all.dedup();
    all
}

impl Fonts {
    /// Qt reports no family for these fields. Fitting a substitute family's width to another family's
    /// text changes its size with the letters, and makes short text take a different size again. The
    /// caret's stable line height supplies the initial size. The screen fitter then matches
    /// visible glyph height and baseline; drawing uses that chosen size from the same fit.
    pub fn request_face(&mut self, request: &crate::Request) -> windows::core::Result<Face> {
        if request.field_id == 0 || self.field_id != Some(request.field_id) {
            self.field_id = Some(request.field_id);
            self.sizes = Default::default();
        }
        self.width_measured = false;
        let Some(font) = request.font.as_ref() else { return Ok(Face::system(request.dpi, LOOK.mirror_system_font_scale)) };
        let qt_guess = font.guessed && request.pixel_fit.is_some_and(|fit| fit.range == crate::FitRange::Field);
        self.field_face(font, request.dpi, request.field, request.caret,
            if qt_guess { None } else { request.line_before.as_ref() })
    }

    pub fn new() -> windows::core::Result<Fonts> {
        // SAFETY: the shared factory and the system collection are created into valid output slots.
        unsafe {
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut system = None;
            dw.GetSystemFontCollection(&mut system, false)?;
            let bundled = bundled_collection(&dw);
            Ok(Fonts { dw, system: system.ok_or_else(windows::core::Error::empty)?, bundled, cache: Vec::new(), last_guess: None, sizes: Default::default(), field_id: None, width_measured: false, spaces: Default::default() })
        }
    }

    /// GDI-compatible ascent and ascent+descent of the family, or `None` if neither the system nor the bundled fonts
    /// have it.
    fn line_of(&self, face: &Face) -> windows::core::Result<Option<FontLine>> {
        Ok(self.locate(face)?.map(|(line, _)| line))
    }

    /// The family's line metrics and the collection holding it: the system first, then the bundled fonts (`None` as
    /// the collection means the system's).
    fn locate(&self, face: &Face) -> windows::core::Result<Option<(FontLine, Option<IDWriteFontCollection>)>> {
        if let Some(line) = line_in(&self.system, face)? {
            return Ok(Some((line, None)));
        }
        if let Some(bundled) = &self.bundled
            && let Some(line) = line_in(bundled, face)?
        {
            return Ok(Some((line, Some(bundled.clone()))));
        }
        Ok(None)
    }

    fn format(&mut self, face: &Face) -> windows::core::Result<&Cached> {
        if let Some(i) = self.cache.iter().position(|c| c.face == *face) {
            return Ok(&self.cache[i]);
        }
        let (used, line, collection, substituted) = match self.locate(face)? {
            Some((line, collection)) => (face.clone(), line, collection, false),
            None => {
                let fallback = Face { family: LOOK.substitute_family.into(), ..face.clone() };
                let line = self.line_of(&fallback)?.ok_or_else(|| {
                    let message = format!("{} not installed", LOOK.substitute_family);
                    windows::core::Error::new(windows::core::HRESULT(0x80004005u32 as i32), message.as_str())
                })?;
                (fallback, line, None, true)
            }
        };
        // SAFETY: the family name is a live HSTRING and the locale a static wide string.
        let format = unsafe {
            self.dw.CreateTextFormat(
                &HSTRING::from(used.family.as_str()),
                collection.as_ref(),
                DWRITE_FONT_WEIGHT(used.weight as i32),
                style(used.italic),
                DWRITE_FONT_STRETCH_NORMAL,
                used.size_px,
                w!("en-us"),
            )?
        };
        if self.cache.len() >= 8 {
            self.cache.remove(0);
        }
        self.cache.push(Cached { face: face.clone(), format, line, substituted });
        Ok(self.cache.last().expect("just pushed"))
    }

    /// Whether the size of the face last returned by [`Fonts::request_face`] was fitted to the width of the field's
    /// text before the caret on this line. The stated size and the caret's height say nothing about a substitute's
    /// horizontal advance.
    pub fn width_measured(&self) -> bool {
        self.width_measured
    }

    /// Whether the requested family resolves to our actual substitute. This
    /// uses the same cached format as drawing, rather than guessing from UIA.
    pub fn substituted(&mut self, face: &Face) -> windows::core::Result<bool> {
        Ok(self.format(face)?.substituted)
    }

    /// The field's font at the monitor's DPI. UI Automation reports the size without the page's zoom,
    /// so the size is fitted: to the width of the text before the caret in the field when it gives that text and its
    /// rectangle ([`crate::geometry::size_from_text`]), else to the caret's height
    /// ([`crate::geometry::calibrated_size`]). An unavailable family is resolved to
    /// the actual substitute before calibration, so page zoom cannot leave it at
    /// the nominal UIA size. Its glyph shapes remain a compatibility limitation.
    pub fn field_face(
        &mut self,
        font: &FieldFont,
        dpi: u32,
        field: crate::Rect,
        caret: Option<crate::Rect>,
        line_before: Option<&(crate::Rect, String)>,
    ) -> windows::core::Result<Face> {
        self.last_guess = None;
        self.width_measured = false;
        if font.guessed {
            return self.guessed_face(font, dpi, field, caret, line_before);
        }
        let face = Face::of_field(font, dpi);
        let line = match self.line_of(&face)? {
            Some(line) => Some(line),
            None => self.line_of(&Face { family: crate::LOOK.substitute_family.into(), ..face.clone() })?,
        };
        let Some(line) = line else { return Ok(face) };
        if let Some(size_px) = self.size_of_line(&face, field, line_before)? {
            self.width_measured = true;
            return Ok(Face { size_px, ..face });
        }
        let Some(caret) = caret else { return Ok(face) };
        let size_px = crate::geometry::calibrated_size(face.size_px, line.line, caret.h);
        Ok(Face { size_px, ..face })
    }

    /// A family that is not the field's own: the user's choice for the app, the editor's settings
    /// (a list, the first installed family drawn) or Segoe UI. Its size: fitted to the field's text before the
    /// caret, else the caret's height as the font's line.
    fn guessed_face(
        &mut self,
        font: &FieldFont,
        dpi: u32,
        field: crate::Rect,
        caret: Option<crate::Rect>,
        line_before: Option<&(crate::Rect, String)>,
    ) -> windows::core::Result<Face> {
        const NOMINAL_PX: f32 = 16.0;
        let face_of = |family: &str, size_px: f32| Face { family: family.into(), size_px, weight: font.weight, italic: font.italic };
        let mut chosen = None;
        for family in font.family.split(',').map(str::trim).filter(|f| !f.is_empty()) {
            let face = face_of(family, NOMINAL_PX);
            if let Some(line) = self.line_of(&face)? {
                chosen = Some((face, line));
                break;
            }
        }
        let Some((nominal, line)) = chosen else {
            // nothing of the list is here: the substitute family at the caret's size
            let face = face_of(crate::LOOK.substitute_family, NOMINAL_PX);
            let size = match (self.line_of(&face)?, caret) {
                (Some(l), Some(c)) if c.h > 0 => c.h as f32 * NOMINAL_PX / l.line,
                _ => crate::geometry::pt_to_px(11.0, dpi),
            };
            self.last_guess = Some((face.family.clone(), None));
            return Ok(face_of(crate::LOOK.substitute_family, size));
        };
        self.last_guess = Some((nominal.family.clone(), None));
        if let Some(size_px) = self.size_of_line(&nominal, field, line_before)? {
            return Ok(Face { size_px, ..nominal });
        }
        let size_px = match caret {
            Some(c) if c.h > 0 => c.h as f32 * NOMINAL_PX / line.line,
            _ => crate::geometry::pt_to_px(11.0, dpi),
        };
        Ok(Face { size_px, ..nominal })
    }

    /// The size of `face`'s family fitted to the field's text before the caret ([`crate::geometry::size_from_text`]),
    /// kept across a trailing space ([`crate::line_size`]).
    fn size_of_line(&mut self, face: &Face, field: crate::Rect, line_before: Option<&(crate::Rect, String)>) -> windows::core::Result<Option<f32>> {
        let Some((rect, text)) = line_before else { return Ok(None) };
        let measured = self.lay(text, face, None)?.text.width;
        let chars = text.chars().filter(|c| !c.is_whitespace()).count();
        let fitted = crate::geometry::size_from_text(face.size_px, measured, rect.w, chars);
        let key = crate::line_size::LineKey { family: face.family.clone(), x: rect.x, h: rect.h };
        let scope = crate::line_size::Scope {
            field: (field.x, field.x + field.w, field.y + field.h),
            stated: (face.size_px * 10.0).round() as i32,
        };
        Ok(self.sizes.settle(scope, key, text, fitted))
    }

    pub fn lay_scaled(&mut self,text:&str,face:&Face,wrap:Option<f32>,scale:f32)->windows::core::Result<Laid> {
        if scale==1.0 { return self.lay(text,face,wrap); }
        if !scale.is_finite() || scale<=0.0 {
            return Err(windows::core::Error::new(windows::core::HRESULT(0x80070057u32 as i32),"invalid text width scale"));
        }
        let mut laid=self.lay(text,face,wrap.map(|width|width/scale))?;
        laid.text.width*=scale;
        Ok(laid)
    }

    /// Spaces of `laid` (one line of `text` at `scale`) advance `space_px` screen pixels, the field's own advance.
    /// An implausible advance (under a tenth or over a whole em) leaves the layout as it is.
    pub fn space_like_the_field(&mut self, laid: &mut Laid, text: &str, face: &Face, scale: f32, space_px: f32) -> windows::core::Result<()> {
        if !text.contains([' ', '\u{a0}']) || !(face.size_px * 0.1..=face.size_px).contains(&space_px) { return Ok(()); }
        let natural = self.lay(" ", face, None)?.text.width;
        let extra = space_px / scale - natural;
        if extra.abs() < 0.05 { return Ok(()); }
        let layout: IDWriteTextLayout1 = laid.layout.cast()?;
        let mut at = 0u32;
        for c in text.chars() {
            let len = c.len_utf16() as u32;
            if c == ' ' || c == '\u{a0}' {
                // SAFETY: the range lies inside the layout's own text.
                unsafe { layout.SetCharacterSpacing(0.0, extra, 0.0, DWRITE_TEXT_RANGE { startPosition: at, length: len })?; }
            }
            at += len;
        }
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: `metrics` is a writable local.
        unsafe { layout.GetMetrics(&mut metrics)?; }
        laid.text.width = metrics.widthIncludingTrailingWhitespace * scale;
        Ok(())
    }

    /// One line (`wrap` = None) or wrapped at `wrap` pixels; never cut.
    pub fn lay(&mut self, text: &str, face: &Face, wrap: Option<f32>) -> windows::core::Result<Laid> {
        let dw = self.dw.clone();
        let cached = self.format(face)?;
        let (format, line, substituted) = (cached.format.clone(), cached.line, cached.substituted);
        let wide: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: the UTF-16 buffer and the format live through the calls; metric outputs are writable locals.
        unsafe {
            let layout = dw.CreateTextLayout(&wide, &format, wrap.unwrap_or(16384.0), 8192.0)?;
            layout.SetWordWrapping(if wrap.is_some() { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP })?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            let mut lines = vec![DWRITE_LINE_METRICS::default(); 64];
            let mut count = 0;
            layout.GetLineMetrics(Some(&mut lines), &mut count)?;
            let width = match wrap {
                Some(max) => metrics.widthIncludingTrailingWhitespace.min(max),
                None => metrics.widthIncludingTrailingWhitespace,
            };
            Ok(Laid {
                layout,
                text: TextBox { width, height: metrics.height, baseline: lines[0].baseline, lines: count.max(1) },
                line,
                substituted,
            })
        }
    }
}

/// Width of a suggestion in the field's font, for `writepilot_core::suggest::placement`. Keep one per thread.
pub struct TextMeasure {
    fonts: Fonts,
}

impl TextMeasure {
    pub fn new() -> Result<TextMeasure, String> {
        Fonts::new().map(|fonts| TextMeasure { fonts }).map_err(|e| format!("DirectWrite: {}", e.message()))
    }

    /// Width in physical pixels of `text` drawn in the field's font at the monitor's DPI, as the hint window draws
    /// it (trailing spaces included).
    pub fn width_px(&mut self, font: &FieldFont, dpi: u32, text: &str) -> Result<f32, String> {
        self.fonts
            .lay(text, &Face::of_field(font, dpi), None)
            .map(|laid| laid.text.width)
            .map_err(|e| format!("text layout: {}", e.message()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hint_spaces_advance_as_far_as_the_fields_and_letters_stay_put() {
        let mut fonts = Fonts::new().expect("DirectWrite");
        let face = Face { family: "Segoe UI".into(), size_px: 31.3, weight: 400, italic: false };
        let scale = 0.97;
        let space = fonts.lay_scaled(" ", &face, None, scale).unwrap().text.width;
        let word = fonts.lay_scaled("vvod", &face, None, scale).unwrap().text.width;
        for field_space in [space + 3.0, space - 2.0] {
            let mut laid = fonts.lay_scaled(" pri vvod", &face, None, scale).unwrap();
            let plain = laid.text.width;
            fonts.space_like_the_field(&mut laid, " pri vvod", &face, scale, field_space).unwrap();
            let expected = plain + 2.0 * (field_space - space);
            assert!((laid.text.width - expected).abs() < 0.5, "{} vs {expected}", laid.text.width);
            // The rest after a typed space starts exactly one field space later than the hint did.
            let mut rest = fonts.lay_scaled("pri vvod", &face, None, scale).unwrap();
            fonts.space_like_the_field(&mut rest, "pri vvod", &face, scale, field_space).unwrap();
            assert!((laid.text.width - field_space - rest.text.width).abs() < 0.5);
        }
        let mut laid = fonts.lay_scaled("vvod", &face, None, scale).unwrap();
        fonts.space_like_the_field(&mut laid, "vvod", &face, scale, space + 3.0).unwrap();
        assert!((laid.text.width - word).abs() < 0.01, "no space, no change");
        let mut laid = fonts.lay_scaled(" vvod", &face, None, scale).unwrap();
        let plain = laid.text.width;
        fonts.space_like_the_field(&mut laid, " vvod", &face, scale, 400.0).unwrap();
        assert_eq!(laid.text.width, plain, "an implausible advance is ignored");
    }

    #[test]
    fn distinct_fields_with_identical_boxes_do_not_share_a_fitted_size() {
        let mut fonts = Fonts::new().expect("DirectWrite");
        let text = "Many real words for this input";
        let mut request = crate::Request { field_id: 1, text: " hint".into(),
            field: crate::Rect {x:100,y:100,w:1000,h:200},
            caret: Some(crate::Rect {x:500,y:110,w:1,h:64}), dpi:216,
            font:Some(FieldFont {family:"Segoe UI".into(),size_pt:13.0,weight:400,italic:false,color:None,guessed:false}),
            placement:crate::Placement::Inline,line:None,line_before:None,line_step:None,pixel_fit:None, free_lines_below: None };
        for (field_id,size_px) in [(1,26.0),(2,38.0),(1,26.0),(0,26.0),(0,38.0)] {
            let source=Face {family:"Segoe UI".into(),size_px,weight:400,italic:false};
            let width=fonts.lay(text,&source,None).unwrap().text.width.round() as i32;
            request.field_id=field_id;
            request.line_before=Some((crate::Rect {x:110,y:110,w:width,h:64},text.into()));
            let actual=fonts.request_face(&request).unwrap();
            assert!((actual.size_px-size_px).abs()<0.2,"field {field_id}: {actual:?}");
        }
    }

    /// An unavailable UIA family must not leave the overlay at 13 pt while
    /// the actual field changes zoom. The source pixels here are Segoe UI.
    #[test]
    fn missing_family_tracks_the_actual_prefix_through_zoom_and_return() {
        let mut fonts = Fonts::new().expect("DirectWrite");
        let font = FieldFont { family: "WritePilot deliberately unavailable family".into(),
            size_pt: 13.0, weight: 400, italic: false, color: None, guessed: false };
        let field = crate::Rect { x: 100, y: 100, w: 1000, h: 180 };
        let text = "Many letters in the actual input";
        for size_px in [39.0, 22.0, 52.0, 39.0] {
            let source = Face { family: crate::LOOK.substitute_family.into(), size_px, weight: 400, italic: false };
            let layout = fonts.lay(text, &source, None).unwrap();
            let line = crate::Rect { x: 110, y: 110, w: layout.text.width.round() as i32,
                h: layout.line.line.round() as i32 };
            let caret = crate::Rect { x: line.x + line.w, w: 1, ..line };
            let actual = fonts.field_face(&font, 216, field, Some(caret), Some(&(line, text.into()))).unwrap();
            assert!((actual.size_px - size_px).abs() < 0.2, "zoom {size_px}: {actual:?}");
            assert!(fonts.lay("hint", &actual, None).unwrap().substituted);
        }
    }
    use crate::{FitRange, PixelFit, Placement, Rect, Request};

    #[test]
    fn qt_guessed_font_keeps_size_for_short_long_and_wrapped_text() {
        let mut fonts = Fonts::new().expect("DirectWrite");
        let mut request = Request { field_id: 0,
            text: "suggestion".into(),
            caret: Some(Rect { x: 1940, y: 1698, w: 0, h: 32 }),
            field: Rect { x: 1694, y: 1690, w: 800, h: 56 },
            dpi: 216,
            font: Some(FieldFont { family: "Segoe UI".into(), size_pt: 0.0, weight: 400, italic: false, color: None, guessed: true }),
            placement: Placement::Inline,
            line: None,
            line_before: None,
            line_step: None,
            pixel_fit: Some(PixelFit { range: FitRange::Field, required: true }),
            free_lines_below: None,
        };
        let initial = fonts.request_face(&request).unwrap();
        assert!(initial.size_px > 0.0);
        // Replay a stable 32 px caret with different prefix widths, including a wrapped
        // logical paragraph for which Qt's last visual rectangle is much narrower than its full text.
        for (width, text) in [
            (28, "abc"),
            (238, "Пример текста"),
            (464, "Пример длинного предложения"),
            (76, "Пример длинного предложения, которое переносится на следующую строку"),
        ] {
            request.line_before = Some((Rect { x: 1702, y: 1698, w: width, h: 32 }, text.into()));
            assert_eq!(fonts.request_face(&request).unwrap(), initial);
        }
        // Non-Qt editors retain their existing width calibration.
        request.pixel_fit = Some(PixelFit { range: FitRange::Line, required: false });
        assert_ne!(fonts.request_face(&request).unwrap().size_px, initial.size_px);
        // A changed line height still changes the Qt size immediately.
        request.pixel_fit = Some(PixelFit { range: FitRange::Field, required: true });
        request.caret.as_mut().unwrap().h = 24;
        assert!(fonts.request_face(&request).unwrap().size_px < initial.size_px);
    }
}
