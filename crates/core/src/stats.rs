//! Statistics: completed and rewritten words per local day and per app or site.
//!
//! - **Completed** words: words of the text typed by accepting a suggestion — `Tab`, the key above `Tab` and a Word
//!   Alternatives pick, all [`Effect::Insert`] of the suggestion machine, counted by [`Effect::Completed`] once the
//!   field holds the inserted text (an insertion the field never took is not counted, and taking the word again
//!   after it counts once). A word the user started and the suggestion
//!   finished counts once: the words are counted in the inserted text alone. Typo fixes and emoji
//!   ([`Effect::Replace`]) and synonyms ([`Effect::ReplaceSelection`]) are not completions and are not counted.
//! - **Rewritten** words: words of the Rewrite variant that replaced the text in the app (only a confirmed
//!   replacement; local and cloud Rewrite alike).
//! - **Day**: the user's local date from the clock in unix milliseconds and the offset from UTC the caller passes (the
//!   core has no clock and no time zones). Only days with at least one word are kept («per active day»).
//! - **App**: [`place_key`] — the domain of the site, otherwise [`app_key`] of the executable, as in per-app rules.
//!
//! Only numbers are kept: the text is counted and forgotten. The database store is separate;
//! [`MemoryStats`] keeps the counters in memory.

use std::collections::BTreeMap;

use crate::apps::app_key;
use crate::suggest::Effect;
use crate::text::is_word_char;

const MS_PER_DAY: i64 = 86_400_000;

/// A local calendar date (proleptic Gregorian).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Day {
    pub year: i32,
    /// 1–12.
    pub month: u8,
    /// 1–31.
    pub day: u8,
}

impl Day {
    /// The local date at `unix_ms` (milliseconds since 1970-01-01 UTC) for a local time `utc_offset_min` minutes
    /// ahead of UTC (Dubai +240, New York in winter −300).
    pub fn local(unix_ms: i64, utc_offset_min: i32) -> Day {
        let local = unix_ms + i64::from(utc_offset_min) * 60_000;
        Day::from_days(local.div_euclid(MS_PER_DAY))
    }

    /// The date `days` days after 1970-01-01 (H. Hinnant's `civil_from_days`).
    pub fn from_days(days: i64) -> Day {
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
        let month = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
        let year = yoe + era * 400 + i64::from(month <= 2);
        Day {
            year: year as i32,
            month,
            day,
        }
    }

    /// Days since 1970-01-01 (H. Hinnant's `days_from_civil`).
    pub fn days(self) -> i64 {
        let (m, d) = (i64::from(self.month), i64::from(self.day));
        let y = i64::from(self.year) - i64::from(m <= 2);
        let era = y.div_euclid(400);
        let yoe = y.rem_euclid(400);
        let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe - 719_468
    }
}

/// Words in `text`: runs of non-space characters with at least one letter or digit. A single space is 0 words.
pub fn words(text: &str) -> u64 {
    text.split_whitespace()
        .filter(|w| w.chars().any(is_word_char))
        .count() as u64
}

/// The key statistics are kept under: the domain of the site (lower case), otherwise [`app_key`] of the executable.
pub fn place_key(exe: &str, domain: Option<&str>) -> String {
    match domain.map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) => d.to_lowercase(),
        None => app_key(exe),
    }
}

/// Completed and rewritten words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Count {
    pub completed: u64,
    pub rewritten: u64,
}

impl Count {
    fn add(&mut self, other: Count) {
        self.completed += other.completed;
        self.rewritten += other.rewritten;
    }

    fn is_empty(self) -> bool {
        self.completed == 0 && self.rewritten == 0
    }
}

/// Where the counters live: in memory here, or in the database. Periods are inclusive.
pub trait StatsStore {
    /// Adds `words` to the counter of `day` and `place` ([`place_key`]).
    fn add(&mut self, day: Day, place: &str, words: Count);
    /// Days of `from..=to` with at least one word, in date order.
    fn by_day(&self, from: Day, to: Day) -> Vec<(Day, Count)>;
    /// Apps and sites with at least one word in `from..=to`, by key.
    fn by_place(&self, from: Day, to: Day) -> Vec<(String, Count)>;
    /// All words in `from..=to`.
    fn total(&self, from: Day, to: Day) -> Count {
        let mut sum = Count::default();
        for (_, c) in self.by_day(from, to) {
            sum.add(c);
        }
        sum
    }
}

/// Counters in memory.
#[derive(Debug, Clone, Default)]
pub struct MemoryStats {
    counts: BTreeMap<(Day, String), Count>,
}

impl MemoryStats {
    pub fn new() -> MemoryStats {
        MemoryStats::default()
    }

    fn within(&self, from: Day, to: Day) -> impl Iterator<Item = (&(Day, String), &Count)> {
        self.counts
            .iter()
            .filter(move |((d, _), _)| *d >= from && *d <= to)
    }
}

impl StatsStore for MemoryStats {
    fn add(&mut self, day: Day, place: &str, words: Count) {
        if !words.is_empty() {
            self.counts
                .entry((day, place.to_string()))
                .or_default()
                .add(words);
        }
    }

    fn by_day(&self, from: Day, to: Day) -> Vec<(Day, Count)> {
        let mut out: BTreeMap<Day, Count> = BTreeMap::new();
        for ((d, _), c) in self.within(from, to) {
            out.entry(*d).or_default().add(*c);
        }
        out.into_iter().filter(|(_, c)| !c.is_empty()).collect()
    }

    fn by_place(&self, from: Day, to: Day) -> Vec<(String, Count)> {
        let mut out: BTreeMap<String, Count> = BTreeMap::new();
        for ((_, p), c) in self.within(from, to) {
            out.entry(p.clone()).or_default().add(*c);
        }
        out.into_iter().filter(|(_, c)| !c.is_empty()).collect()
    }
}

/// Words completed by these effects of the suggestion machine: only [`Effect::Completed`] (accepting a suggestion or
/// picking a Word Alternative, once the field holds the inserted text).
pub fn completed_words(effects: &[Effect]) -> u64 {
    effects
        .iter()
        .map(|e| match e {
            Effect::Completed { text } => words(text),
            _ => 0,
        })
        .sum()
}

/// When and where words were written: the clock, the local offset and the field's app and site.
#[derive(Debug, Clone, Copy)]
pub struct At<'a> {
    pub unix_ms: i64,
    pub utc_offset_min: i32,
    pub exe: &'a str,
    pub domain: Option<&'a str>,
}

impl At<'_> {
    fn day(&self) -> Day {
        Day::local(self.unix_ms, self.utc_offset_min)
    }

    fn place(&self) -> String {
        place_key(self.exe, self.domain)
    }
}

/// Counts the completed words of a batch of effects the caller is about to carry out.
pub fn observe_effects(store: &mut dyn StatsStore, at: At<'_>, effects: &[Effect]) {
    let n = completed_words(effects);
    store.add(
        at.day(),
        &at.place(),
        Count {
            completed: n,
            rewritten: 0,
        },
    );
}

/// Counts a Rewrite variant that replaced the text in the app (after the replacement was confirmed).
pub fn observe_rewrite(store: &mut dyn StatsStore, at: At<'_>, replaced_with: &str) {
    store.add(
        at.day(),
        &at.place(),
        Count {
            completed: 0,
            rewritten: words(replaced_with),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(year: i32, month: u8, day: u8) -> Day {
        Day { year, month, day }
    }

    /// Unix milliseconds of a UTC date and time.
    fn utc(day: Day, h: i64, m: i64) -> i64 {
        day.days() * MS_PER_DAY + (h * 60 + m) * 60_000
    }

    #[test]
    fn calendar_dates_round_trip() {
        assert_eq!(Day::from_days(0), d(1970, 1, 1));
        assert_eq!(Day::from_days(-1), d(1969, 12, 31));
        assert_eq!(d(2000, 3, 1).days(), 11_017);
        assert_eq!(Day::from_days(d(2028, 2, 29).days() + 1), d(2028, 3, 1));
        assert_eq!(
            Day::from_days(d(2027, 2, 28).days() + 1),
            d(2027, 3, 1),
            "2027 is not a leap year"
        );
        assert_eq!(
            Day::from_days(d(2100, 2, 28).days() + 1),
            d(2100, 3, 1),
            "2100 is not a leap year"
        );
        for n in -800_000..800_000 {
            assert_eq!(Day::from_days(n).days(), n);
        }
    }

    #[test]
    fn local_day_follows_the_offset() {
        // +4:00 (Dubai): 23:59 and 00:01 local
        let at = utc(d(2026, 11, 12), 19, 59);
        assert_eq!(Day::local(at, 240), d(2026, 11, 12));
        assert_eq!(Day::local(at + 2 * 60_000, 240), d(2026, 11, 13));
        assert_eq!(Day::local(at, 0), d(2026, 11, 12));
        // −5:00: 23:59 local on 12 November is 04:59 UTC on 13 November
        let at = utc(d(2026, 11, 13), 4, 59);
        assert_eq!(Day::local(at, -300), d(2026, 11, 12));
        assert_eq!(Day::local(at + 2 * 60_000, -300), d(2026, 11, 13));
        assert_eq!(Day::local(at, 0), d(2026, 11, 13));
        // leap day: 29 February 2028, 23:59 and 00:01 local at +4:00
        let at = utc(d(2028, 2, 29), 19, 59);
        assert_eq!(Day::local(at, 240), d(2028, 2, 29));
        assert_eq!(Day::local(at + 2 * 60_000, 240), d(2028, 3, 1));
        assert_eq!(Day::local(utc(d(2028, 3, 1), 3, 0), -300), d(2028, 2, 29));
    }

    #[test]
    fn words_of_inserted_text() {
        // «wor» typed by the user, «ld is» from the suggestion: «world» and «is»
        assert_eq!(words("ld is"), 2);
        assert_eq!(words(" "), 0);
        assert_eq!(words(""), 0);
        assert_eq!(words(" reply,"), 1);
        assert_eq!(words(" — and 42 "), 2, "a dash alone is not a word");
        assert_eq!(words("привет мир"), 2);
    }

    #[test]
    fn only_confirmed_inserts_of_the_suggestion_machine_count() {
        let fx = vec![
            Effect::Completed {
                text: "ld is".into(),
            },
            Effect::Completed { text: " ".into() },
            Effect::Insert {
                text: "not landed yet".into(),
            },
            Effect::Replace {
                delete: 4,
                after: 0,
                text: "the ".into(),
            },
            Effect::ReplaceSelection {
                text: "fast".into(),
            },
            Effect::Show {
                text: " a test".into(),
            },
        ];
        assert_eq!(completed_words(&fx), 2);
        assert_eq!(
            completed_words(&[Effect::Replace {
                delete: 1,
                after: 0,
                text: "😀".into()
            }]),
            0
        );
    }

    #[test]
    fn counters_by_day_by_app_and_for_a_period() {
        let mut s = MemoryStats::new();
        let day1 = utc(d(2026, 11, 12), 10, 0);
        let day2 = utc(d(2026, 11, 13), 10, 0);
        let note = |ms| At {
            unix_ms: ms,
            utc_offset_min: 240,
            exe: r"C:\Windows\notepad.exe",
            domain: None,
        };
        let site = |ms| At {
            unix_ms: ms,
            utc_offset_min: 240,
            exe: "chrome.exe",
            domain: Some("Mail.Example.com"),
        };
        let chrome = |ms| At {
            unix_ms: ms,
            utc_offset_min: 240,
            exe: "chrome.exe",
            domain: None,
        };
        observe_effects(
            &mut s,
            note(day1),
            &[Effect::Completed {
                text: "ld is".into(),
            }],
        );
        observe_effects(
            &mut s,
            note(day1),
            &[
                Effect::Completed {
                    text: " fine today".into(),
                },
                Effect::Hide(crate::suggest::HideReason::Accepted),
            ],
        );
        observe_effects(
            &mut s,
            site(day1),
            &[Effect::Completed {
                text: " thanks".into(),
            }],
        );
        observe_rewrite(&mut s, site(day2), "Thank you for the quick reply.");
        observe_effects(
            &mut s,
            chrome(day2),
            &[Effect::Completed { text: " ".into() }],
        );
        observe_effects(
            &mut s,
            chrome(day2),
            &[Effect::ReplaceSelection {
                text: "fast".into(),
            }],
        );
        let (from, to) = (d(2026, 11, 1), d(2026, 11, 30));
        assert_eq!(
            s.by_day(from, to),
            vec![
                (
                    d(2026, 11, 12),
                    Count {
                        completed: 5,
                        rewritten: 0
                    }
                ),
                (
                    d(2026, 11, 13),
                    Count {
                        completed: 0,
                        rewritten: 6
                    }
                )
            ]
        );
        assert_eq!(
            s.by_place(from, to),
            vec![
                (
                    "mail.example.com".to_string(),
                    Count {
                        completed: 1,
                        rewritten: 6
                    }
                ),
                (
                    "notepad".to_string(),
                    Count {
                        completed: 4,
                        rewritten: 0
                    }
                )
            ],
            "the site apart from the browser; nothing counted for chrome itself"
        );
        assert_eq!(
            s.total(from, to),
            Count {
                completed: 5,
                rewritten: 6
            }
        );
        // one day only
        assert_eq!(
            s.total(d(2026, 11, 13), d(2026, 11, 13)),
            Count {
                completed: 0,
                rewritten: 6
            }
        );
        assert_eq!(
            s.by_place(d(2026, 11, 13), d(2026, 11, 13)),
            vec![(
                "mail.example.com".to_string(),
                Count {
                    completed: 0,
                    rewritten: 6
                }
            )]
        );
        assert_eq!(s.by_day(d(2026, 11, 14), d(2026, 12, 31)), vec![]);
    }

    #[test]
    fn accepting_a_suggestion_in_the_machine_is_counted() {
        use crate::suggest::{Field, Reply, Settings, Suggester};
        let mut m = Suggester::new(Settings::default());
        let fx = m.on_field(
            Field::text("notepad.exe", 1, "Hello there, the wor", ""),
            1000,
        );
        let ticket = fx
            .iter()
            .find_map(|e| match e {
                Effect::Request { ticket, .. } => Some(*ticket),
                _ => None,
            })
            .expect("a request");
        m.on_reply(
            Reply::Done {
                ticket,
                text: "ld is big".into(),
            },
            1010,
        );
        let keys = m.keys();
        let offered = keys.offered.expect("a suggestion is offered");
        let fx = m.on_command(
            crate::keys::Command::AcceptAll {
                lineage: offered.lineage,
                from: offered.start,
                to: offered.end,
            },
            1020,
        );
        assert!(
            fx.contains(&Effect::Insert {
                text: "ld is big".into()
            }),
            "{fx:?}"
        );
        assert_eq!(completed_words(&fx), 0, "not in the field yet");
        let fx = m.on_field(
            Field::text("notepad.exe", 1, "Hello there, the world is big", ""),
            1040,
        );
        let mut s = MemoryStats::new();
        observe_effects(
            &mut s,
            At {
                unix_ms: 0,
                utc_offset_min: 0,
                exe: "notepad.exe",
                domain: None,
            },
            &fx,
        );
        assert_eq!(
            s.total(d(1970, 1, 1), d(1970, 1, 1)),
            Count {
                completed: 3,
                rewritten: 0
            }
        );
    }
}
