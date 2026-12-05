//! The tray icon while a download runs: a progress ring with the percent in its middle, drawn into an RGBA buffer; and the mark of
//! screen recognition on the application's icon while recognition runs.

/// Side of the icon in pixels (Windows scales a 32 px tray icon down to 16–24 px on most displays).
pub const SIZE: u32 = 32;

const CENTER: f32 = (SIZE as f32 - 1.0) / 2.0;
const RING_OUTER: f32 = 15.5;
const RING_INNER: f32 = 11.0;
/// The disc under the digits: dark on both a light and a dark taskbar, so white digits read on either.
const DISC: f32 = 10.5;
const ACCENT: [u8; 3] = [0x3b, 0x82, 0xf6];
const TRACK: [u8; 4] = [0x8a, 0x8f, 0x9c, 0xb0];
const DISC_RGBA: [u8; 4] = [0x1f, 0x21, 0x28, 0xf0];

/// Digits 0–9 in a 3×5 font, one row per byte, bit 2 = left column.
const FONT: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111],
    [0b010, 0b110, 0b010, 0b010, 0b111],
    [0b111, 0b001, 0b111, 0b100, 0b111],
    [0b111, 0b001, 0b111, 0b001, 0b111],
    [0b101, 0b101, 0b111, 0b001, 0b001],
    [0b111, 0b100, 0b111, 0b001, 0b111],
    [0b111, 0b100, 0b111, 0b101, 0b111],
    [0b111, 0b001, 0b010, 0b010, 0b010],
    [0b111, 0b101, 0b111, 0b101, 0b111],
    [0b111, 0b101, 0b111, 0b001, 0b111],
];
/// Each font pixel is this many icon pixels.
const SCALE: u32 = 2;

fn blend(px: &mut [u8], rgba: [u8; 4], coverage: f32) {
    let a = (rgba[3] as f32 / 255.0) * coverage.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let under = px[3] as f32 / 255.0;
    let out = a + under * (1.0 - a);
    for c in 0..3 {
        let v = (rgba[c] as f32 * a + px[c] as f32 * under * (1.0 - a)) / out;
        px[c] = v.round() as u8;
    }
    px[3] = (out * 255.0).round() as u8;
}

/// The icon for `percent` (0–100) as RGBA rows, `SIZE` × `SIZE`.
pub fn progress_icon(percent: u8) -> Vec<u8> {
    let percent = percent.min(100);
    let mut buf = vec![0u8; (SIZE * SIZE * 4) as usize];
    let done = percent as f32 / 100.0;
    for y in 0..SIZE {
        for x in 0..SIZE {
            let (dx, dy) = (x as f32 - CENTER, y as f32 - CENTER);
            let r = (dx * dx + dy * dy).sqrt();
            let px = &mut buf[((y * SIZE + x) * 4) as usize..][..4];
            // Edges smoothed over one pixel.
            let ring = (RING_OUTER - r + 0.5).min(r - RING_INNER + 0.5);
            if ring > 0.0 {
                // Clockwise from the top.
                let angle = dx.atan2(-dy).rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU;
                let color = if angle < done { [ACCENT[0], ACCENT[1], ACCENT[2], 0xff] } else { TRACK };
                blend(px, color, ring);
            }
            blend(px, DISC_RGBA, DISC - r + 0.5);
        }
    }
    let digits: Vec<usize> = if percent >= 100 { vec![1, 0, 0] } else { percent.to_string().bytes().map(|b| (b - b'0') as usize).collect() };
    // 100 does not fit at scale 2: it is drawn at scale 1.
    let scale = if digits.len() > 2 { 1 } else { SCALE };
    let (w, h) = (3 * scale, 5 * scale);
    let gap = scale;
    let total = digits.len() as u32 * w + (digits.len() as u32 - 1) * gap;
    let (x0, y0) = ((SIZE - total) / 2, (SIZE - h) / 2);
    for (i, d) in digits.iter().enumerate() {
        let left = x0 + i as u32 * (w + gap);
        for (row, bits) in FONT[*d].iter().enumerate() {
            for col in 0..3u32 {
                if bits & (0b100 >> col) == 0 {
                    continue;
                }
                for sy in 0..scale {
                    for sx in 0..scale {
                        let (x, y) = (left + col * scale + sx, y0 + row as u32 * scale + sy);
                        let px = &mut buf[((y * SIZE + x) * 4) as usize..][..4];
                        px.copy_from_slice(&[0xff, 0xff, 0xff, 0xff]);
                    }
                }
            }
        }
    }
    buf
}

/// The application's icon (`rgba`, `w` × `h`) with the mark of screen recognition: an accent dot with a dark rim in
/// its lower right corner, readable on a light and a dark taskbar.
pub fn recognizing_mark(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut buf = rgba.to_vec();
    if buf.len() < (w * h * 4) as usize {
        buf.resize((w * h * 4) as usize, 0);
    }
    let side = w.min(h) as f32;
    let (radius, rim) = (side * 0.22, (side * 0.06).max(1.0));
    let (cx, cy) = (w as f32 - radius - rim - 0.5, h as f32 - radius - rim - 0.5);
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = (x as f32 - cx, y as f32 - cy);
            let r = (dx * dx + dy * dy).sqrt();
            let px = &mut buf[((y * w + x) * 4) as usize..][..4];
            blend(px, DISC_RGBA, radius + rim - r + 0.5);
            blend(px, [ACCENT[0], ACCENT[1], ACCENT[2], 0xff], radius - r + 0.5);
        }
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(buf: &[u8], x: u32, y: u32) -> [u8; 4] {
        let i = ((y * SIZE + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    }

    fn is_accent(p: [u8; 4]) -> bool {
        p[3] > 0xc0 && p[2] > 0xd0 && p[0] < 0x80
    }

    #[test]
    fn ring_fills_clockwise_from_the_top() {
        // The ring band at the top (x 15–16, y 1–2), right (x 29, y 15), bottom (y 29) and left (x 2).
        let (top, right, bottom, left) = ((16, 2), (29, 15), (15, 29), (2, 16));
        let at = |p: u8, (x, y): (u32, u32)| is_accent(px(&progress_icon(p), x, y));
        assert!(!at(0, top) && !at(0, right) && !at(0, bottom) && !at(0, left));
        assert!(at(30, right) && !at(20, right));
        assert!(at(55, bottom) && !at(45, bottom));
        assert!(at(80, left) && !at(70, left));
        assert!(at(100, top) && at(100, right) && at(100, bottom) && at(100, left));
        // Outside the ring the corners stay transparent.
        assert_eq!(px(&progress_icon(50), 0, 0)[3], 0);
        assert_eq!(px(&progress_icon(50), 31, 31)[3], 0);
    }

    #[test]
    fn percent_is_written_in_the_middle() {
        let white = |buf: &[u8]| (0..SIZE).flat_map(|y| (0..SIZE).map(move |x| (x, y))).filter(|&(x, y)| px(buf, x, y) == [0xff; 4]).count();
        // "34": 3 = 11 font pixels, 4 = 9; each is 2×2 icon pixels.
        assert_eq!(white(&progress_icon(34)), (11 + 9) * 4);
        // "7": one digit, 7 font pixels.
        assert_eq!(white(&progress_icon(7)), 7 * 4);
        // "100" at scale 1: 1 = 8, 0 = 12, 0 = 12.
        assert_eq!(white(&progress_icon(100)), 8 + 12 + 12);
        // The digits stay inside the dark disc.
        let buf = progress_icon(88);
        for y in 0..SIZE {
            for x in 0..SIZE {
                if px(&buf, x, y) == [0xff; 4] {
                    let (dx, dy) = (x as f32 - CENTER, y as f32 - CENTER);
                    assert!((dx * dx + dy * dy).sqrt() < DISC, "({x}, {y})");
                }
            }
        }
        assert_eq!(progress_icon(250), progress_icon(100));
    }

    #[test]
    fn the_recognition_mark_sits_in_the_lower_right_corner_and_leaves_the_rest() {
        let icon: Vec<u8> = (0..SIZE * SIZE).flat_map(|_| [0x10, 0x20, 0x30, 0xff]).collect();
        let marked = recognizing_mark(&icon, SIZE, SIZE);
        let at = |buf: &[u8], x: u32, y: u32| px(buf, x, y);
        // the dot's middle is the accent, the top left of the icon is untouched
        assert!(is_accent(at(&marked, 23, 23)), "{:?}", at(&marked, 23, 23));
        assert_eq!(at(&marked, 2, 2), [0x10, 0x20, 0x30, 0xff]);
        assert_eq!(at(&marked, 16, 2), [0x10, 0x20, 0x30, 0xff]);
        assert_ne!(marked, icon);
    }
}
