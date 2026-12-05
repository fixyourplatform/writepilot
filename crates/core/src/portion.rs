//! Size of one Rewrite prompt portion.
//!
//! The Rewrite prompt is read in portions so that a suggestion waits at most for one portion: interrupting a
//! computation on a video card does not work in llama.cpp. 128 tokens on a video card and 32 on the processor are the
//! upper bounds recommended by a measurement of a suggestion during Rewrite. A portion is also
//! limited by time: with the prompt reading speed measured at warm-up it shrinks until one uninterruptible piece fits
//! the given time, so on weak hardware it gets smaller.

use std::time::Duration;

/// Upper bound of a portion on a video card.
pub const GPU_MAX_PORTION: u32 = 128;
/// Upper bound of a portion on the processor.
pub const CPU_MAX_PORTION: u32 = 32;

/// Tokens per Rewrite prompt portion. `prompt_tokens_per_s` is the reading speed measured on this machine,
/// `budget` the time one uninterruptible portion may take. An unknown speed (zero, negative, not finite) leaves the
/// upper bound; the result is never below one token.
///
/// The speed is measured on a batch of the upper-bound size; smaller batches read fewer tokens per second, so a
/// portion cut to fit the budget can take somewhat longer than the budget. That is why the budget is a parameter set
/// with margin, not the latency target itself.
pub fn rewrite_portion(gpu: bool, prompt_tokens_per_s: f64, budget: Duration) -> u32 {
    let cap = if gpu { GPU_MAX_PORTION } else { CPU_MAX_PORTION };
    if !prompt_tokens_per_s.is_finite() || prompt_tokens_per_s <= 0.0 {
        return cap;
    }
    let fit = (prompt_tokens_per_s * budget.as_secs_f64()).floor();
    if fit >= f64::from(cap) { cap } else { (fit as u32).max(1) }
}

/// Fewest new tokens a Rewrite must have room for: below this the variant would be cut off mid-sentence.
pub const MIN_REWRITE_ROOM: usize = 32;

/// Why a local Rewrite gives no variant when the model reached its bound of new tokens instead of ending its turn:
/// the variant is cut off or repeating, so it must not replace the text — as a cut cloud answer
/// (`CloudError::Incomplete`).
pub const VARIANT_CUT: &str =
    "The variant did not fit into the local model and was cut off. The text will not be applied: shorten the text or choose a cloud model.";

/// Room a variant needs to fit: half of the requested bound. The requested bound (`core::rewrite::output_tokens`)
/// is twice the expected length of the variant, estimated on the high side, plus a margin: the other half guards
/// against a model that repeats itself, it is not needed for the variant.
pub fn variant_need(requested: usize) -> usize {
    requested.div_ceil(2)
}

/// New tokens one Rewrite may produce: the requested bound cut to the room left in a context of `n_ctx` tokens after
/// the prompt and one token of reserve. Less room than the variant needs ([`variant_need`], at least
/// [`MIN_REWRITE_ROOM`]) is an error: the text is too long for this model, and a variant started anyway would be cut
/// off before its end.
pub fn rewrite_room(prompt_tokens: usize, requested: usize, n_ctx: usize) -> Result<usize, String> {
    let room = n_ctx.saturating_sub(prompt_tokens + 1);
    let need = variant_need(requested).max(MIN_REWRITE_ROOM);
    if room < need {
        return Err(format!(
            "Rewrite text too long for the local model: {prompt_tokens} prompt tokens leave {room} of the context of {n_ctx}, the variant needs about {need}. Shorten the text or choose a cloud model."
        ));
    }
    Ok(requested.min(room))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn rewrite_room_is_cut_to_what_the_context_leaves() {
        // a measured run: 270 prompt tokens, 8192 requested, context 4096 — refused before the fix
        assert_eq!(rewrite_room(270, 8192, 4096), Err("Rewrite text too long for the local model: 270 prompt tokens leave 3825 of the context of 4096, the variant needs about 4096. Shorten the text or choose a cloud model.".into()));
        assert_eq!(rewrite_room(270, 7000, 4096), Ok(3825), "half the bound fits: the bound is cut to the room");
        assert_eq!(rewrite_room(270, 100, 4096), Ok(100), "a smaller request stays as it is");
        assert_eq!(rewrite_room(4096 - 1 - 32, 40, 4096), Ok(32));
        assert!(rewrite_room(4096 - 1 - 31, 40, 4096).is_err());
        assert!(rewrite_room(5000, 8192, 4096).is_err(), "a prompt larger than the context");
        assert_eq!(rewrite_room(100, 0, 4096), Ok(0), "a bound of zero needs no room");
    }

    #[test]
    fn a_long_text_is_refused_when_its_variant_cannot_fit() {
        // 8000 characters of English, about 2330 prompt tokens, the variant about
        // 2000 tokens; the context left 1765 and the start of the variant was shown as complete
        use crate::rewrite::{Action, Length, RewriteContext, build, output_tokens};
        let text = "word ".repeat(1600);
        let req = build(&text, &Action::Improve, &RewriteContext::default()).unwrap();
        assert_eq!(req.local_max_tokens, output_tokens(&text, Length::Same));
        assert!(rewrite_room(2330, req.local_max_tokens as usize, 4096).is_err(), "8000 characters do not fit 4096");
        // 2000 characters (about 500 real tokens of text, 750 with the instruction) fit with room to spare
        let short = "word ".repeat(400);
        let req = build(&short, &Action::Improve, &RewriteContext::default()).unwrap();
        assert_eq!(rewrite_room(750, req.local_max_tokens as usize, 4096), Ok(req.local_max_tokens as usize), "the whole bound fits");
    }

    #[test]
    fn fast_hardware_gets_the_upper_bound() {
        // CUDA on the RTX 5080 reads about 1500 tokens in 45 ms (33 000 tokens/s)
        assert_eq!(rewrite_portion(true, 33_000.0, MS(110)), 128);
        // the processor of the same machine: 32 tokens took 109 ms (about 300 tokens/s)
        assert_eq!(rewrite_portion(false, 300.0, MS(110)), 32);
        assert_eq!(rewrite_portion(false, 1e9, MS(110)), 32, "the processor never exceeds 32");
    }

    #[test]
    fn slow_hardware_gets_a_smaller_portion() {
        assert_eq!(rewrite_portion(false, 100.0, MS(110)), 11);
        assert_eq!(rewrite_portion(true, 500.0, MS(100)), 50);
        assert_eq!(rewrite_portion(true, 1279.0, MS(100)), 127);
        assert_eq!(rewrite_portion(true, 1280.0, MS(100)), 128);
    }

    #[test]
    fn never_below_one_token() {
        assert_eq!(rewrite_portion(false, 5.0, MS(100)), 1);
        assert_eq!(rewrite_portion(true, 100.0, Duration::ZERO), 1);
    }

    #[test]
    fn unknown_speed_keeps_the_upper_bound() {
        assert_eq!(rewrite_portion(true, 0.0, MS(100)), 128);
        assert_eq!(rewrite_portion(false, f64::NAN, MS(100)), 32);
        assert_eq!(rewrite_portion(false, -3.0, MS(100)), 32);
        assert_eq!(rewrite_portion(true, f64::INFINITY, MS(100)), 128);
    }
}
