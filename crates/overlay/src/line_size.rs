//! The field's font size fitted to the text before the caret, kept for the line.
//!
//! The size is the reported (or nominal) size times the field's width of the text before the caret over the width
//! the same text has in our font. When the family is a guess (Telegram: Segoe UI for the field's own
//! font) or the field draws whole-pixel advances (Qt), that ratio depends on which letters the text holds: in the
//! Telegram field it moved between two sizes some 6 % apart from letter to letter, and with it the
//! panel's height (47 or 50 px) and the baseline predicted from the size, so the fitted shift (−1 or −5 px) and the
//! panel jumped up and down. A size fitted for the line is kept and replaced only by a fit to a text at least twice as
//! long (more letters average the guess out), so it settles after a few changes and never flips back. A text that
//! ends with whitespace never sets it (a space the field draws wider or narrower than DirectWrite's).
//!
//! The kept sizes belong to one field and one stated size: another field, or the field's stated size
//! changed (zoom, another font size), forgets them, so a size kept in one field is never drawn in another.

/// The line a size belongs to: the font family and the left edge and height of the text before the caret. Not its
/// top: a fit moves the rectangles it draws with, and the lines of one field share their font anyway.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineKey {
    pub family: String,
    pub x: i32,
    pub h: i32,
}

/// Lines remembered.
const LINES: usize = 16;

/// Whose lines are kept: the field (the request tells no element of its own; its left and right edges and bottom stand
/// for it — a Telegram field grows upwards with its lines, its bottom stays) and the size it states, tenths of a pixel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scope {
    pub field: (i32, i32, i32),
    pub stated: i32,
}

#[derive(Debug, Default)]
pub struct LineSizes {
    scope: Option<Scope>,
    /// The size kept for each line and the characters (not whitespace) of the text it was fitted to.
    lines: Vec<(LineKey, f32, usize)>,
}

/// A kept size is replaced by a fit to a text with at least this many times its characters (not whitespace).
pub const REFIT_GROWTH: usize = 2;

impl LineSizes {
    /// The size to draw `text` (the text before the caret on the line `key`) in, given `fitted`, the size fitted to it
    /// now (`None`: too short to fit). The size kept for the line, if any, unless `text` ends with a letter and has at
    /// least [`REFIT_GROWTH`] times the characters of the text the kept size was fitted to: then `fitted` is kept.
    pub fn settle(&mut self, scope: Scope, key: LineKey, text: &str, fitted: Option<f32>) -> Option<f32> {
        if self.scope != Some(scope) {
            self.scope = Some(scope);
            self.lines.clear();
        }
        let chars = text.chars().filter(|c| !c.is_whitespace()).count();
        let kept = self.lines.iter().find(|(k, ..)| *k == key).map(|&(_, size, of)| (size, of));
        let refit = !text.ends_with(char::is_whitespace) && kept.is_none_or(|(_, of)| chars >= of * REFIT_GROWTH);
        match (fitted, kept) {
            (Some(size), _) if refit => {
                self.lines.retain(|(k, ..)| *k != key);
                if self.lines.len() >= LINES {
                    self.lines.remove(0);
                }
                self.lines.push((key, size, chars));
                Some(size)
            }
            (_, Some((size, _))) => Some(size),
            (fitted, None) => fitted,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(x: i32) -> LineKey {
        LineKey { family: "Segoe UI".into(), x, h: 32 }
    }

    const FIELD: Scope = Scope { field: (1490, 2390, 1750), stated: 200 };

    /// Telegram: the space after a word moved the fitted size, the hint narrowed by 3 px
    /// and went 1 px up; with the size kept it stays put until the next letter.
    #[test]
    fn a_trailing_space_keeps_the_size_of_the_word_before_it() {
        let mut s = LineSizes::default();
        assert_eq!(s.settle(FIELD, key(1500), "Привет, как", Some(25.4)), Some(25.4));
        assert_eq!(s.settle(FIELD, key(1500), "Привет, как ", Some(25.6)), Some(25.4));
        assert_eq!(s.settle(FIELD, key(1500), "Привет, как д", Some(25.5)), Some(25.4), "one more letter keeps it");
        assert_eq!(s.settle(FIELD, key(1500), "Привет, как д ", Some(25.3)), Some(25.4));
    }

    #[test]
    fn another_line_or_nothing_kept_takes_the_fitted_size() {
        let mut s = LineSizes::default();
        assert_eq!(s.settle(FIELD, key(1500), "first ", Some(25.6)), Some(25.6), "nothing kept yet");
        s.settle(FIELD, key(1500), "first word", Some(25.4));
        assert_eq!(s.settle(FIELD, key(1658), "second ", Some(25.6)), Some(25.6), "another line");
        assert_eq!(s.settle(FIELD, key(1500), "fi ", None), Some(25.4), "kept even when the text is too short to fit");
        assert_eq!(s.settle(FIELD, key(1500), "fi", None), Some(25.4), "a short text keeps the line's size");
        assert_eq!(s.settle(FIELD, key(1700), "fi", None), None, "a short text on a line with nothing kept fits nothing");
    }

    /// A size kept in one field is not drawn in another at the same left edge and
    /// height, nor after the field's stated size changed.
    #[test]
    fn another_field_or_stated_size_forgets_the_kept_sizes() {
        let mut s = LineSizes::default();
        s.settle(FIELD, key(1500), "Привет, как", Some(25.4));
        let other = Scope { field: (1490, 2000, 900), ..FIELD };
        assert_eq!(s.settle(other, key(1500), "word ", Some(30.0)), Some(30.0), "another field");
        s.settle(FIELD, key(1500), "Привет, как", Some(25.4));
        let zoomed = Scope { stated: 240, ..FIELD };
        assert_eq!(s.settle(zoomed, key(1500), "Привет, как ", Some(30.5)), Some(30.5), "the stated size changed");
        assert_eq!(s.settle(zoomed, key(1500), "Привет, как д ", None), None, "nothing kept from before the change");
    }

    /// Telegram: the size fitted letter by letter moved between two values some
    /// 6 % apart (panel 47 or 50 px high, shift −1 or −5 px); the line keeps one size, replaced only by a fit to a
    /// text twice as long, and never goes back to the other value while the text grows by a few letters.
    #[test]
    fn a_size_flipping_from_letter_to_letter_stays_one_for_the_line() {
        let mut s = LineSizes::default();
        // the fitted sizes alternate between two values as the letters change
        let fits = [
            ("Пример", 26.3),
            ("Пример д", 27.9),
            ("Пример дл", 26.3),
            ("Пример длин", 27.9),
            ("Пример длинно", 26.9),
            ("Пример длинного ", 27.9),
            ("Пример длинного п", 26.3),
            ("Пример длинного предл", 27.9),
            ("Пример длинного предложе", 26.3),
        ];
        let drawn: Vec<Option<f32>> = fits.iter().map(|&(t, f)| s.settle(FIELD, key(1562), t, Some(f))).collect();
        let (a, b) = (Some(26.3), Some(26.9));
        assert_eq!(drawn, vec![a, a, a, a, b, b, b, b, b], "6 letters kept until 12, then 12 kept until 24");
        assert_eq!(s.settle(FIELD, key(1562), "Пример длинного предложения", Some(27.1)), Some(27.1), "25 letters fit again");
        // the caret moved back into the text: fewer letters keep the size
        assert_eq!(s.settle(FIELD, key(1562), "При", None), Some(27.1));
        assert_eq!(s.settle(FIELD, key(1562), "Пример", Some(26.3)), Some(27.1));
    }
}
