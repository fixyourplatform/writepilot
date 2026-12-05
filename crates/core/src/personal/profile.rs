//! «Personalize word choice» and the profile line.
//!
//! The profile is a line of excerpts of the user's own stored texts: those of the current app or site first, then the
//! newest of the others. It goes into the stable start of the request as data, not instructions
//! ([`crate::prompt::stable_part`]). It is built from what is stored at the moment, so deleting texts deletes the
//! profile built from them.
//!
//! The same input always gives the same text, byte for byte, so the engine's cache of the stable start holds. Each
//! excerpt is on one line; excerpts are apart by an empty line ([`SEPARATOR`]).

/// «Personalize word choice»: Off, Low, Medium and Strong; «Medium is a good starting point».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Strength {
    /// The data is kept but does not influence suggestions.
    Off,
    Low,
    #[default]
    Medium,
    Strong,
}

impl Strength {
    /// Most characters of the profile line. The step doubles from Low to Strong, and
    /// Strong stays below the 2000 characters of the screen context ([`crate::prompt::MAX_SCREEN_CHARS`]).
    pub fn max_chars(self) -> usize {
        match self {
            Strength::Off => 0,
            Strength::Low => 300,
            Strength::Medium => 800,
            Strength::Strong => 1600,
        }
    }
}

/// One stored text, as the store gives it back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Writing {
    /// [`super::scope`] of the field it was written in.
    pub scope: String,
    pub text: String,
    /// When it was recorded, Unix seconds (the store's `created`).
    pub created: i64,
}

/// Most characters of one excerpt, so even Low shows the user's writing from more than one place when it can.
pub const MAX_EXCERPT_CHARS: usize = 400;
/// An excerpt shorter than this is not added: a few words say nothing about word choice.
pub const MIN_EXCERPT_CHARS: usize = 40;
/// Between excerpts: an empty line, as between the parts of a request. A separator of text such as « | » was taken by the model for
/// part of the writing: after a finished sentence it went on with « | » and the next excerpt, which showed as a hint
/// starting with «|» or vanished a moment later as a copy of the typed text. A line break ends a suggestion instead.
pub const SEPARATOR: &str = "\n\n";

/// The text on one line: every run of spaces and line breaks becomes one space.
fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The end of `s` of at most `n` characters, starting at a word if it was cut.
fn tail(s: &str, n: usize) -> &str {
    let count = s.chars().count();
    if count <= n {
        return s;
    }
    let start = s.char_indices().nth(count - n).map_or(s.len(), |(i, _)| i);
    let cut = &s[start..];
    match cut.find(' ') {
        Some(i) if s[..start].chars().next_back().is_some_and(|c| c != ' ') => &cut[i + 1..],
        _ => cut.trim_start(),
    }
}

/// The profile line for a field of `scope`.
pub fn build(texts: &[Writing], scope: &str, strength: Strength) -> String {
    let budget = strength.max_chars();
    if budget == 0 {
        return String::new();
    }
    let mut order: Vec<&Writing> = texts.iter().collect();
    // current scope first, then newest first; equal times by text, so the order never depends on the input order
    order.sort_by(|a, b| {
        let here = |w: &Writing| !w.scope.eq_ignore_ascii_case(scope);
        here(a).cmp(&here(b)).then(b.created.cmp(&a.created)).then(a.text.cmp(&b.text))
    });
    let mut out = String::new();
    let mut used = 0;
    for w in order {
        let sep = if out.is_empty() { 0 } else { SEPARATOR.chars().count() };
        let room = budget.saturating_sub(used + sep).min(MAX_EXCERPT_CHARS);
        if room < MIN_EXCERPT_CHARS {
            break;
        }
        let line = one_line(&w.text);
        let excerpt = tail(&line, room);
        if excerpt.chars().count() < MIN_EXCERPT_CHARS {
            continue;
        }
        if !out.is_empty() {
            out.push_str(SEPARATOR);
        }
        out.push_str(excerpt);
        used += sep + excerpt.chars().count();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(scope: &str, text: &str, created: i64) -> Writing {
        Writing { scope: scope.into(), text: text.into(), created }
    }

    fn sentence(tag: &str, words: usize) -> String {
        (0..words).map(|i| format!("{tag}{i}")).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn off_gives_nothing_even_with_data() {
        let texts = [w("telegram", &sentence("a", 30), 1)];
        assert_eq!(build(&texts, "telegram", Strength::Off), "");
        assert_eq!(Strength::default(), Strength::Medium);
    }

    #[test]
    fn bounds_of_each_strength() {
        let texts: Vec<Writing> = (0..20).map(|i| w("x", &sentence(&format!("w{i}x"), 200), i)).collect();
        for (s, max) in [(Strength::Low, 300), (Strength::Medium, 800), (Strength::Strong, 1600)] {
            let p = build(&texts, "x", s);
            let n = p.chars().count();
            assert!(n <= max, "{s:?}: {n}");
            assert!(n > max - MAX_EXCERPT_CHARS.min(max) / 2, "{s:?} fills its budget: {n}");
            assert!(p.split(SEPARATOR).all(|e| !e.contains('\n')), "each excerpt on one line");
        }
        // Low takes one excerpt of 300 characters at most, Medium two of 400
        assert_eq!(build(&texts, "x", Strength::Low).matches(SEPARATOR).count(), 0);
        assert_eq!(build(&texts, "x", Strength::Medium).matches(SEPARATOR).count(), 1);
        assert_eq!(build(&texts, "x", Strength::Strong).matches(SEPARATOR).count(), 3);
    }

    #[test]
    fn current_scope_first_then_newest_others() {
        let texts = [
            w("mail.google.com", "Добрый день, коллеги. Прошу согласовать бюджет до пятницы.", 5),
            w("telegram", "ну давай завтра созвонимся, у меня тут завал по работе", 1),
            w("winword", "The quarterly report shows a steady increase in revenue.", 9),
        ];
        let p = build(&texts, "telegram", Strength::Strong);
        assert_eq!(
            p,
            "ну давай завтра созвонимся, у меня тут завал по работе\n\nThe quarterly report shows a steady increase in \
             revenue.\n\nДобрый день, коллеги. Прошу согласовать бюджет до пятницы."
        );
        // scope compared without case, as the per-app settings are
        assert!(build(&texts, "Telegram", Strength::Strong).starts_with("ну давай"));
    }

    #[test]
    fn same_input_same_line_whatever_the_order() {
        let a = [w("x", &sentence("p", 20), 3), w("y", &sentence("q", 20), 3), w("z", &sentence("r", 20), 7)];
        let b = [a[2].clone(), a[0].clone(), a[1].clone()];
        assert_eq!(build(&a, "y", Strength::Medium), build(&b, "y", Strength::Medium));
        assert!(build(&a, "y", Strength::Medium).starts_with("q"));
    }

    #[test]
    fn excerpt_is_the_end_of_the_text_from_a_word_on_one_line() {
        let long = format!("{}\n\nlast words here", sentence("start", 100));
        let p = build(&[w("x", &long, 1)], "x", Strength::Low);
        assert!(p.ends_with("last words here"), "{p}");
        assert!(p.starts_with("start"), "the cut starts at a whole word: {p}");
        assert!(!p.contains('\n'));
        // too short to say anything
        assert_eq!(build(&[w("x", "ok", 1)], "x", Strength::Strong), "");
    }
}
