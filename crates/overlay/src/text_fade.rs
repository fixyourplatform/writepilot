//! Opacity of newly appended text, in DirectWrite's UTF-16 coordinates.

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Range {
    pub start: u32,
    pub len: u32,
    pub opacity: f32,
}

#[derive(Debug, Default)]
pub struct TextFade {
    text: String,
    runs: Vec<(u32, u32, Option<Instant>)>,
}

impl TextFade {
    pub fn reset(&mut self, text: &str) {
        self.text = text.to_owned();
        self.runs.clear();
    }

    /// Append new runs as pending: preparing the frame must not consume their fade time.
    pub fn update(&mut self, text: &str) {
        if text == self.text {
            return;
        }
        let old_len = self.text.encode_utf16().count() as u32;
        let new_len = text.encode_utf16().count() as u32;
        if !self.text.is_empty() && text.starts_with(&self.text) {
            self.runs.push((old_len, new_len - old_len, None));
        } else if let Some(removed_bytes) = overlapping_suffix_start(&self.text, text) {
            let removed = self.text[..removed_bytes].encode_utf16().count() as u32;
            let kept = old_len - removed;
            self.runs.retain_mut(|(start, len, _)| {
                let end = start.saturating_add(*len).saturating_sub(removed);
                *start = start.saturating_sub(removed);
                *len = end.saturating_sub(*start);
                *len > 0
            });
            if new_len > kept {
                self.runs.push((kept, new_len - kept, None));
            }
        } else {
            self.runs.clear();
        }
        self.text = text.to_owned();
    }

    /// Start only pending runs once a frame containing them has been successfully presented.
    /// Subsequent frames do not restart runs that are already fading.
    pub fn presented(&mut self, now: Instant) {
        for (_, _, at) in &mut self.runs {
            at.get_or_insert(now);
        }
    }

    /// Returns pending spans at zero opacity and spans still fading. The remainder is opaque.
    pub fn ranges(&self, now: Instant, duration: Duration) -> Vec<Range> {
        self.runs.iter().filter_map(|&(start, len, at)| {
            let Some(at) = at else {
                return Some(Range { start, len, opacity: 0.0 });
            };
            let elapsed = now.saturating_duration_since(at);
            (elapsed < duration).then(|| {
                let u = elapsed.as_secs_f32() / duration.as_secs_f32();
                Range { start, len, opacity: 2.0 * u - u * u }
            })
        }).collect()
    }

    pub fn discard_finished(&mut self, now: Instant, duration: Duration) {
        self.runs.retain(|&(_, _, at)| at.is_none_or(|at| now.saturating_duration_since(at) < duration));
    }
}

/// Text alone cannot distinguish repeated matching suffixes. Keep the longest overlap:
/// this assumes the least prefix was removed and never fades more new text than necessary.
/// No overlap means an unrelated replacement; only UTF-8 character boundaries are considered.
fn overlapping_suffix_start(old: &str, new: &str) -> Option<usize> {
    if old.ends_with(new) {
        return Some(old.len() - new.len());
    }
    old.char_indices().skip(1).find_map(|(start, _)| {
        new.starts_with(&old[start..]).then_some(start)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LENGTH: Duration = Duration::from_millis(120);

    #[test]
    fn slow_frame_preparation_does_not_consume_the_new_text_fade() {
        let t = Instant::now();
        let prepared = t + LENGTH * 5;
        let mut f = TextFade::default();
        f.reset("Hello");
        f.update("Hello world");
        f.discard_finished(prepared, LENGTH);
        assert_eq!(f.ranges(prepared, LENGTH), vec![Range { start: 5, len: 6, opacity: 0.0 }],
            "text not yet presented must remain pending after arbitrarily slow frame preparation");
        f.presented(prepared);
        assert_eq!(f.ranges(prepared, LENGTH), vec![Range { start: 5, len: 6, opacity: 0.0 }]);
        assert_eq!(f.ranges(prepared + LENGTH / 2, LENGTH), vec![Range { start: 5, len: 6, opacity: 0.75 }]);
        assert!(f.ranges(prepared + LENGTH, LENGTH).is_empty());
    }

    #[test]
    fn appended_words_fade_without_dimming_the_visible_prefix() {
        let t = Instant::now();
        let mut f = TextFade::default();
        f.reset("Hello");
        f.update("Hello world");
        assert_eq!(f.ranges(t, LENGTH), vec![Range { start: 5, len: 6, opacity: 0.0 }]);
        f.presented(t);
        assert_eq!(f.ranges(t + LENGTH / 2, LENGTH), vec![Range { start: 5, len: 6, opacity: 0.75 }]);
        assert!(f.ranges(t + LENGTH, LENGTH).is_empty());
    }

    #[test]
    fn another_token_does_not_restart_the_previous_tokens_fade() {
        let t = Instant::now();
        let mut f = TextFade::default();
        f.reset("one");
        f.update("one two");
        f.presented(t);
        f.update("one two three");
        f.presented(t + LENGTH / 2);
        assert_eq!(f.ranges(t + LENGTH / 2, LENGTH), vec![
            Range { start: 3, len: 4, opacity: 0.75 },
            Range { start: 7, len: 6, opacity: 0.0 },
        ]);
    }

    #[test]
    fn accepting_a_prefix_preserves_the_remaining_utf16_fade() {
        let t = Instant::now();
        let mut f = TextFade::default();
        f.reset("Привет");
        f.update("Привет 🦙 мир");
        f.presented(t);
        f.update("🦙 мир");
        assert_eq!(f.ranges(t + LENGTH / 2, LENGTH), vec![Range { start: 0, len: 6, opacity: 0.75 }]);
        f.update("совсем другое");
        assert!(f.ranges(t + LENGTH / 2, LENGTH).is_empty());
    }

    #[test]
    fn second_pending_increment_survives_while_the_first_fade_finishes() {
        let t = Instant::now();
        let prepared = t + LENGTH * 5;
        let mut f = TextFade::default();
        f.reset("one");
        f.update("one two");
        f.presented(t);
        f.update("one two three");
        f.discard_finished(prepared, LENGTH);
        assert_eq!(f.ranges(prepared, LENGTH), vec![Range { start: 7, len: 6, opacity: 0.0 }]);
        f.presented(prepared);
        f.presented(prepared + LENGTH / 2);
        assert_eq!(f.ranges(prepared + LENGTH / 2, LENGTH), vec![Range { start: 7, len: 6, opacity: 0.75 }]);
    }

    #[test]
    fn removing_a_utf16_prefix_keeps_pending_runs_until_presentation() {
        let t = Instant::now();
        let prepared = t + LENGTH * 5;
        let mut f = TextFade::default();
        f.reset("Привет");
        f.update("Привет 🦙");
        f.update("Привет 🦙 мир");
        f.update("🦙 мир");
        f.discard_finished(prepared, LENGTH);
        assert_eq!(f.ranges(prepared, LENGTH), vec![
            Range { start: 0, len: 2, opacity: 0.0 },
            Range { start: 2, len: 4, opacity: 0.0 },
        ]);
        f.presented(prepared);
        assert_eq!(f.ranges(prepared + LENGTH / 2, LENGTH), vec![
            Range { start: 0, len: 2, opacity: 0.75 },
            Range { start: 2, len: 4, opacity: 0.75 },
        ]);
    }

    #[test]
    fn accepting_a_utf16_prefix_and_appending_tokens_preserves_both_fades() {
        let t = Instant::now();
        let mut f = TextFade::default();
        f.reset("Привет");
        f.update("Привет 🦙 мир");
        f.presented(t);
        f.update("🦙 мир дальше");
        assert_eq!(f.ranges(t + LENGTH / 2, LENGTH), vec![
            Range { start: 0, len: 6, opacity: 0.75 },
            Range { start: 6, len: 7, opacity: 0.0 },
        ]);
        f.presented(t + LENGTH / 2);
        assert_eq!(f.ranges(t + LENGTH * 3 / 4, LENGTH), vec![
            Range { start: 0, len: 6, opacity: 0.9375 },
            Range { start: 6, len: 7, opacity: 0.4375 },
        ]);
    }

    #[test]
    fn ambiguous_overlap_preserves_the_longest_matching_suffix() {
        let t = Instant::now();
        let mut f = TextFade::default();
        f.reset("ab");
        f.update("ababab");
        f.presented(t);
        f.update("abab tail");
        assert_eq!(f.ranges(t + LENGTH / 2, LENGTH), vec![
            Range { start: 0, len: 4, opacity: 0.75 },
            Range { start: 4, len: 5, opacity: 0.0 },
        ]);
    }

    #[test]
    fn unchanged_text_does_not_start_a_new_animation() {
        let t = Instant::now();
        let mut f = TextFade::default();
        f.reset("old");
        f.update("old new");
        f.presented(t);
        f.update("old new");
        f.presented(t + LENGTH / 2);
        assert_eq!(f.ranges(t + LENGTH / 2, LENGTH), vec![Range { start: 3, len: 4, opacity: 0.75 }]);
        f.reset("");
        f.update("new suggestion");
        assert!(f.ranges(t, LENGTH).is_empty(), "the window itself fades in the first text");
    }
}
