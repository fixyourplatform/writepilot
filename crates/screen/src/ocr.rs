//! `Windows.Media.Ocr` on a picture in memory, and the whole way from a window to the recognized lines.

use std::collections::HashMap;
use std::time::Instant;

use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;
use windows::Win32::Foundation::HWND;
use windows::core::{HSTRING, Result};
use writepilot_core::prompt::MAX_SCREEN_CHARS;
use writepilot_core::screen::{
    CapturePlan, OcrLine, Rect, needs_latin_rerun, ocr_languages, plan_capture_over, screen_text,
};

use crate::capture::{Frame, capture, fail};
use crate::win::{monitor_rect, per_monitor_v2, window, windows_above};

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

/// The lines of one recognition and how they were read.
#[derive(Debug, Clone, Default)]
pub struct Reading {
    pub lines: Vec<OcrLine>,
    /// The recognizer language whose lines these are.
    pub language: Option<String>,
    /// The first (Cyrillic) pass read a Latin-script text and the Latin recognizer read it again.
    pub latin_rerun: bool,
    /// Milliseconds of each recognizer pass.
    pub passes_ms: Vec<f64>,
}

/// Milliseconds of each step of [`Recognizer::snapshot`], for the diagnostics screen.
#[derive(Debug, Clone, Default)]
pub struct Timings {
    /// Target window, monitor, windows above and the plan.
    pub windows_ms: f64,
    pub capture_ms: f64,
    pub recognize_ms: Vec<f64>,
    pub total_ms: f64,
}

/// The result of [`Recognizer::snapshot`]. `plan` is `None` when nothing is captured (a password manager, a remote
/// desktop, a window off its monitor); `lines` are then empty.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub plan: Option<CapturePlan>,
    /// Recognizer languages chosen for this capture, in the order to run them.
    pub languages: Vec<String>,
    pub reading: Reading,
    pub timings: Timings,
}

/// Recognizers by language tag, created once and kept.
pub struct Recognizer {
    available: Vec<String>,
    engines: HashMap<String, OcrEngine>,
}

impl Recognizer {
    pub fn new() -> Result<Recognizer> {
        Ok(Recognizer { available: Recognizer::available_languages()?, engines: HashMap::new() })
    }

    /// Language tags the recognizer has on this machine.
    pub fn available_languages() -> Result<Vec<String>> {
        let mut tags = Vec::new();
        for language in OcrEngine::AvailableRecognizerLanguages()? {
            tags.push(language.LanguageTag()?.to_string());
        }
        Ok(tags)
    }

    /// The tags found by [`Recognizer::new`].
    pub fn available(&self) -> &[String] {
        &self.available
    }

    fn engine(&mut self, tag: &str) -> Result<&OcrEngine> {
        if !self.engines.contains_key(tag) {
            let language = Language::CreateLanguage(&HSTRING::from(tag))?;
            if !OcrEngine::IsLanguageSupported(&language)? {
                return Err(fail(&format!(
                    "OCR language {tag} is not installed; install it with: Add-WindowsCapability -Online -Name \"Language.OCR~~~{tag}~0.0.1.0\" (a full tag such as ru-RU)"
                )));
            }
            let engine = OcrEngine::TryCreateFromLanguage(&language)?;
            self.engines.insert(tag.to_string(), engine);
        }
        Ok(&self.engines[tag])
    }

    /// The lines one recognizer finds in `frame`, a capture made by `plan`. A line's rectangle is the union of its
    /// words' rectangles brought back to screen pixels (divided by `plan.scale`, moved by the area's corner).
    pub fn recognize(&mut self, frame: &Frame, plan: &CapturePlan, language: &str) -> Result<Vec<OcrLine>> {
        let engine = self.engine(language)?;
        let buffer = CryptographicBuffer::CreateFromByteArray(&frame.bgra)?;
        let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
            &buffer,
            BitmapPixelFormat::Bgra8,
            frame.width,
            frame.height,
            BitmapAlphaMode::Premultiplied,
        )?;
        let result = engine.RecognizeAsync(&bitmap)?.join();
        // the copy of the pixels goes as soon as the recognizer is done with it
        let _ = bitmap.Close();
        drop(buffer);
        let scale = plan.scale.max(1) as f32;
        let mut lines = Vec::new();
        for line in result?.Lines()? {
            let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            for word in line.Words()? {
                let r = word.BoundingRect()?;
                x0 = x0.min(r.X);
                y0 = y0.min(r.Y);
                x1 = x1.max(r.X + r.Width);
                y1 = y1.max(r.Y + r.Height);
            }
            if x0 > x1 {
                continue; // a line without words
            }
            let (left, top) = ((x0 / scale).floor() as i32, (y0 / scale).floor() as i32);
            let (right, bottom) = ((x1 / scale).ceil() as i32, (y1 / scale).ceil() as i32);
            lines.push(OcrLine {
                text: line.Text()?.to_string(),
                rect: Rect { x: plan.area.x + left, y: plan.area.y + top, w: right - left, h: bottom - top },
            });
        }
        Ok(lines)
    }

    /// `frame` read with `languages` ([`ocr_languages`]): the first; when there are two and the first (Cyrillic) pass
    /// reads a Latin-script text ([`needs_latin_rerun`]), the second instead.
    pub fn read(&mut self, frame: &Frame, plan: &CapturePlan, languages: &[String]) -> Result<Reading> {
        let Some(first) = languages.first() else {
            return Err(fail("no OCR language is installed on this machine"));
        };
        let started = Instant::now();
        let lines = self.recognize(frame, plan, first)?;
        let mut reading = Reading { lines, language: Some(first.clone()), latin_rerun: false, passes_ms: vec![ms(started)] };
        if let Some(latin) = languages.get(1) {
            let text: Vec<&str> = reading.lines.iter().map(|l| l.text.as_str()).collect();
            if needs_latin_rerun(&text.join("\n")) {
                let started = Instant::now();
                reading.lines = self.recognize(frame, plan, latin)?;
                reading.language = Some(latin.clone());
                reading.latin_rerun = true;
                reading.passes_ms.push(ms(started));
            }
        }
        Ok(reading)
    }

    /// The whole way for the field `field` (physical screen pixels) in the top-level window `target`: the windows,
    /// [`plan_capture_over`] (no frame when the list of windows above is not whole), [`capture`], [`ocr_languages`]
    /// for `preferred` (the language of the app rule, then the keyboard layouts), [`Recognizer::read`]. The frame is
    /// dropped right after recognition. Fails when the thread is not Per-Monitor-V2 DPI aware: window rectangles and
    /// the picture would be in different pixels.
    pub fn snapshot(&mut self, target: HWND, field: Rect, preferred: &[String]) -> Result<Snapshot> {
        if !per_monitor_v2() {
            return Err(fail("the screen snapshot needs a Per-Monitor-V2 DPI aware thread"));
        }
        let started = Instant::now();
        let target_window = window(target);
        let plan = plan_capture_over(&target_window, field, monitor_rect(target), &windows_above(target));
        let mut snap = Snapshot { languages: ocr_languages(preferred, &self.available), ..Snapshot::default() };
        snap.timings.windows_ms = ms(started);
        if let Some(plan) = plan {
            let t = Instant::now();
            let frame = capture(&plan)?;
            snap.timings.capture_ms = ms(t);
            let reading = self.read(&frame, &plan, &snap.languages);
            drop(frame);
            snap.reading = reading?;
            snap.timings.recognize_ms = snap.reading.passes_ms.clone();
            snap.plan = Some(plan);
        }
        snap.timings.total_ms = ms(started);
        Ok(snap)
    }

    /// The screen text of a request for the field `field` in the top-level window `hwnd` (a raw handle, as the field
    /// reader gives it): [`Recognizer::snapshot`], then the nearest lines outside the field within
    /// [`MAX_SCREEN_CHARS`] ([`screen_text`]). Nothing captured gives an empty text.
    pub fn screen_context(&mut self, hwnd: isize, field: Rect, preferred: &[String]) -> Result<String> {
        let snap = self.snapshot(HWND(hwnd as *mut core::ffi::c_void), field, preferred)?;
        Ok(screen_text(&snap.reading.lines, field, MAX_SCREEN_CHARS))
    }
}

#[cfg(test)]
mod tests {
    //! Recognition of prepared pictures (`tests/data`) through the product's path: the picture stands in for
    //! the screen as a memory DC, the plan comes from `plan_capture`, `stretch` enlarges and masks it as `capture`
    //! does, and `Recognizer::read` picks the recognizer as `snapshot` does. Every case needs the Russian and English
    //! recognizers: without one the test fails with the install command.

    use super::*;
    use crate::capture::stretch;
    use std::path::PathBuf;
    use windows::Graphics::Imaging::{BitmapDecoder, BitmapTransform, ColorManagementMode, ExifOrientationMode};
    use windows::Storage::{FileAccessMode, StorageFile};
    use windows::Win32::Graphics::Gdi::{
        BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject,
        SelectObject,
    };
    use writepilot_core::screen::{Window, plan_capture};

    fn testdata(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)
    }

    /// The PNG decoded into BGRA pixels in memory (reading the test's own file is the only file access).
    fn decode(name: &str) -> Frame {
        let path = std::path::absolute(testdata(&format!("{name}.png"))).unwrap();
        let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str())).unwrap().join().unwrap();
        let stream = file.OpenAsync(FileAccessMode::Read).unwrap().join().unwrap();
        let decoder = BitmapDecoder::CreateAsync(&stream).unwrap().join().unwrap();
        let (width, height) = (decoder.PixelWidth().unwrap() as i32, decoder.PixelHeight().unwrap() as i32);
        let pixels = decoder
            .GetPixelDataTransformedAsync(
                BitmapPixelFormat::Bgra8,
                BitmapAlphaMode::Premultiplied,
                &BitmapTransform::new().unwrap(),
                ExifOrientationMode::IgnoreExifOrientation,
                ColorManagementMode::DoNotColorManage,
            )
            .unwrap()
            .join()
            .unwrap()
            .DetachPixelData()
            .unwrap();
        Frame { width, height, bgra: pixels.to_vec() }
    }

    /// `picture` shown as a window at (`left`, `top`) of a monitor, captured for a field along its bottom edge: what
    /// `capture` would give, made by the same `stretch` from a memory DC holding the picture.
    fn captured(picture: &Frame, left: i32, top: i32, masks: &[Rect]) -> (CapturePlan, Frame) {
        let target = Window { id: 1, app: "chat.exe".into(), rect: Rect { x: left, y: top, w: picture.width, h: picture.height } };
        let field = Rect { x: left, y: top + picture.height - 1, w: picture.width, h: 1 };
        let monitor = Rect { x: 0, y: 0, w: 2560, h: 1440 };
        let mut plan = plan_capture(&target, field, monitor, &[]).expect("a plan");
        assert_eq!(plan.area, target.rect, "the whole small window is captured");
        assert_eq!(plan.scale, 2, "small text is enlarged twice");
        plan.masks = masks.to_vec();
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: picture.width,
                biHeight: -picture.height,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: a memory DC and a DIB of exactly the picture's size; the picture's bytes are copied into the DIB's
        // pixels, which are valid while it lives; both are deleted at the end.
        unsafe {
            let dc = CreateCompatibleDC(None);
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let dib = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
            std::ptr::copy_nonoverlapping(picture.bgra.as_ptr(), bits as *mut u8, picture.bgra.len());
            let old = SelectObject(dc, dib.into());
            // the picture's corner is the window's corner: the area starts at the picture's (0, 0)
            let frame = stretch(dc, plan.area.x - left, plan.area.y - top, &plan).unwrap();
            SelectObject(dc, old);
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(dc);
            (plan, frame)
        }
    }

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace()
            .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase())
            .filter(|w| !w.is_empty())
            .collect()
    }

    /// Share of expected words found in the recognized text, each recognized word used once.
    fn word_recall(expected: &str, recognized: &str) -> f64 {
        let expected = words(expected);
        if expected.is_empty() {
            return 1.0;
        }
        let mut pool = words(recognized);
        let mut found = 0usize;
        for word in &expected {
            if let Some(i) = pool.iter().position(|w| w == word) {
                pool.swap_remove(i);
                found += 1;
            }
        }
        found as f64 / expected.len() as f64
    }

    /// The layouts of a Russian user: Russian, then English.
    fn layouts() -> Vec<String> {
        vec!["ru".to_string(), "en-US".to_string()]
    }

    fn recognizer() -> Recognizer {
        let r = Recognizer::new().expect("recognizer languages");
        for tag in ["ru", "en-US"] {
            assert!(
                r.available().iter().any(|a| a.split('-').next() == tag.split('-').next()),
                "OCR language {tag} is not installed; install it with: Add-WindowsCapability -Online -Name \"Language.OCR~~~{}~0.0.1.0\"; available: {:?}",
                if tag == "ru" { "ru-RU" } else { tag },
                r.available()
            );
        }
        r
    }

    fn read(name: &str) -> (Reading, CapturePlan, String) {
        let mut r = recognizer();
        let picture = decode(name);
        let (plan, frame) = captured(&picture, 300, 200, &[]);
        let languages = ocr_languages(&layouts(), r.available());
        let reading = r.read(&frame, &plan, &languages).unwrap_or_else(|e| panic!("{name}: {}", e.message()));
        let text: Vec<&str> = reading.lines.iter().map(|l| l.text.as_str()).collect();
        (reading.clone(), plan, text.join("\n"))
    }

    fn check(name: &str) -> Reading {
        let expected = std::fs::read_to_string(testdata(&format!("{name}.txt"))).expect("expected text");
        let (reading, plan, text) = read(name);
        let recall = word_recall(&expected, &text);
        println!("{name} [{:?}, rerun {}]: recall {recall:.3}, {:?} ms\n{text}", reading.language, reading.latin_rerun, reading.passes_ms);
        assert!(recall >= 0.95, "{name}: recall {recall:.3} below 0.95\nrecognized:\n{text}");
        for line in &reading.lines {
            assert!(
                line.rect.intersect(&plan.area) == Some(line.rect),
                "{name}: line {:?} lies outside the captured area {:?} in screen pixels",
                line.rect,
                plan.area
            );
        }
        reading
    }

    #[test]
    fn russian_paragraph() {
        let r = check("ru-paragraph");
        assert!(!r.latin_rerun);
        assert_eq!(r.language.as_deref().map(|l| &l[..2]), Some("ru"));
    }

    #[test]
    fn english_paragraph_goes_to_the_latin_recognizer() {
        let r = check("en-paragraph");
        assert!(r.latin_rerun, "the Russian pass read Latin text and the English recognizer read it again");
        assert_eq!(r.language.as_deref().map(|l| &l[..2]), Some("en"));
        assert_eq!(r.passes_ms.len(), 2);
    }

    #[test]
    fn mixed_russian_and_english_stays_with_the_russian_recognizer() {
        let r = check("mixed-ru-en");
        assert!(!r.latin_rerun);
    }

    #[test]
    fn small_light_russian_enlarged() {
        check("ru-small-light");
    }

    #[test]
    fn small_light_english_enlarged() {
        let r = check("en-small-light");
        assert!(r.latin_rerun);
    }

    #[test]
    fn lines_come_back_in_screen_pixels_of_the_window() {
        let (reading, plan, _) = read("en-paragraph");
        assert_eq!(plan.area, Rect { x: 300, y: 200, w: 913, h: 106 });
        assert!(reading.lines.len() >= 2, "{:?}", reading.lines);
        let first = &reading.lines[0];
        // the text starts near the picture's left edge and top, not at the doubled coordinates of the enlarged frame
        assert!(first.rect.x >= 300 && first.rect.x < 300 + 100, "{:?}", first.rect);
        assert!(first.rect.y >= 200 && first.rect.y < 200 + 50, "{:?}", first.rect);
        assert!(first.rect.w > 300 && first.rect.w <= 913, "{:?}", first.rect);
    }

    #[test]
    fn masked_part_is_not_recognized() {
        let mut r = recognizer();
        let picture = decode("en-paragraph");
        let languages = ocr_languages(&layouts(), r.available());
        // everything masked: no line at all
        let all = Rect { x: 0, y: 0, w: picture.width, h: picture.height };
        let (plan, frame) = captured(&picture, 0, 0, &[all]);
        assert!(frame.bgra.chunks_exact(4).all(|p| p == [0, 0, 0, 255]), "the mask is painted black in the frame");
        assert!(r.read(&frame, &plan, &languages).unwrap().lines.is_empty());
        // the right half masked: what is read lies in the left half, and there is less of it
        let half = Rect { x: picture.width / 2, y: 0, w: picture.width - picture.width / 2, h: picture.height };
        let (plan, frame) = captured(&picture, 0, 0, &[half]);
        let lines = r.read(&frame, &plan, &languages).unwrap().lines;
        assert!(!lines.is_empty());
        for l in &lines {
            assert!(l.rect.right() <= picture.width / 2 + 2, "{l:?} reaches into the mask");
        }
        let expected = std::fs::read_to_string(testdata("en-paragraph.txt")).unwrap();
        let text: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        let recall = word_recall(&expected, &text.join("\n"));
        assert!(recall > 0.2 && recall < 0.7, "about half the words: {recall:.3}");
    }
}
