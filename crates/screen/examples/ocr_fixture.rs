//! Headless production OCR check: draws only fixed synthetic text into a memory DC.
//! No windows, screen capture, keyboard input, user files or installation. Safe in SSH session 0.
#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    use windows::Win32::Foundation::{COLORREF, RECT};
    use windows::Win32::Graphics::Gdi::*;
    use windows::core::{Error, HRESULT, w};
    use writepilot_core::screen::{CapturePlan, Rect, ocr_languages};
    use writepilot_screen::{Frame, Recognizer};

    fn picture(lines: &[&str]) -> windows::core::Result<Frame> {
        let (width, height) = (1400, 180);
        // SAFETY: all GDI objects below are memory-only, live until restored/deleted in this scope.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return Err(Error::from_thread());
            }
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            {
                Ok(value) => value,
                Err(error) => {
                    let _ = DeleteDC(dc);
                    return Err(error);
                }
            };
            let old_bitmap = SelectObject(dc, bitmap.into());
            let font = CreateFontW(
                -28,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                0,
                w!("Segoe UI"),
            );
            if font.is_invalid() {
                let error = Error::from_thread();
                SelectObject(dc, old_bitmap);
                let _ = DeleteObject(bitmap.into());
                let _ = DeleteDC(dc);
                return Err(error);
            }
            let old_font = SelectObject(dc, font.into());
            let area = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            FillRect(dc, &area, HBRUSH(GetStockObject(WHITE_BRUSH).0));
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0));
            let mut painted = true;
            for (row, text) in lines.iter().enumerate() {
                let wide: Vec<u16> = text.encode_utf16().collect();
                painted &= TextOutW(dc, 20, 20 + row as i32 * 44, &wide).as_bool();
            }
            let _ = GdiFlush();
            let mut bgra = if bits.is_null() {
                Vec::new()
            } else {
                std::slice::from_raw_parts(bits.cast::<u8>(), (width * height * 4) as usize)
                    .to_vec()
            };
            SelectObject(dc, old_font);
            SelectObject(dc, old_bitmap);
            let _ = DeleteObject(font.into());
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
            if !painted || bgra.is_empty() {
                return Err(Error::new(
                    HRESULT(0x80004005u32 as i32),
                    "synthetic memory drawing failed",
                ));
            }
            for pixel in bgra.chunks_exact_mut(4) {
                pixel[3] = 255;
            }
            Ok(Frame {
                width,
                height,
                bgra,
            })
        }
    }
    fn words(text: &str) -> Vec<String> {
        text.split_whitespace()
            .map(|w| {
                w.trim_matches(|c: char| !c.is_alphanumeric())
                    .to_lowercase()
            })
            .filter(|w| !w.is_empty())
            .collect()
    }
    let mut recognizer = Recognizer::new()?;
    println!("AVAILABLE: {:?}", recognizer.available());
    let ru = recognizer
        .available()
        .iter()
        .find(|tag| tag.starts_with("ru"))
        .cloned();
    let en = recognizer
        .available()
        .iter()
        .find(|tag| tag.starts_with("en"))
        .cloned();
    let (Some(ru), Some(en)) = (ru, en) else {
        return Err(Error::new(
            HRESULT(0x80004005u32 as i32),
            "both Russian and English OCR are required",
        ));
    };
    let cases = [
        (
            "english",
            vec!["Anna will bring the printed slides to the meeting tomorrow."],
            vec![en.clone()],
        ),
        (
            "russian",
            vec!["Анна отправит готовый отчёт в пятницу после обеда."],
            vec![ru.clone()],
        ),
        (
            "mixed",
            vec![
                "Anna will bring the printed slides tomorrow.",
                "Анна отправит готовый отчёт в пятницу.",
            ],
            vec![ru.clone()],
        ),
        (
            "latin-rerun",
            vec!["Please bring the printed slides to the office tomorrow."],
            ocr_languages(&[ru.clone(), en.clone()], recognizer.available()),
        ),
    ];
    let mut passed = 0;
    for (name, source, languages) in cases {
        let frame = picture(&source)?;
        let plan = CapturePlan {
            area: Rect {
                x: 0,
                y: 0,
                w: frame.width,
                h: frame.height,
            },
            scale: 1,
            masks: vec![],
        };
        let reading = recognizer.read(&frame, &plan, &languages)?;
        let expected = words(&source.join(" "));
        let actual = words(
            &reading
                .lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>()
                .join(" "),
        );
        let exact = expected == actual;
        let valid_boxes = !reading.lines.is_empty()
            && reading.lines.iter().all(|line| {
                line.rect.x >= 0
                    && line.rect.y >= 0
                    && line.rect.w > 0
                    && line.rect.h > 0
                    && line.rect.right() <= frame.width
                    && line.rect.bottom() <= frame.height
            });
        let rerun = name != "latin-rerun" || (reading.latin_rerun && reading.passes_ms.len() == 2);
        let ok = exact && valid_boxes && rerun;
        passed += usize::from(ok);
        println!(
            "CASE {name}: pass={ok}, exact_words={exact}, valid_boxes={valid_boxes}, latin_rerun={}, language={:?}, passes_ms={:?}, recognized={actual:?}",
            reading.latin_rerun, reading.language, reading.passes_ms
        );
    }
    println!("SUMMARY: production memory OCR {passed}/4");
    if passed != 4 {
        return Err(Error::new(
            HRESULT(0x80004005u32 as i32),
            "production OCR fixture failed",
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    eprintln!("This example requires Windows; no OCR check was performed.");
    std::process::exit(2);
}
