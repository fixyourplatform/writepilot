//! Around the recommended model:
//!
//! - the free disk space a model download needs, and the lighter model the program takes when the recommended one does
//!   not fit the disk (a smaller model is installed and the program says why);
//! - when to offer the user to switch to a new recommendation («Model Update Recommended»).

use serde::{Deserialize, Serialize};

/// Free space kept on the disk of the models beyond the file being downloaded: the model file is written in place
/// (no second copy), but the same disk holds the speed cache, the encrypted history, the logs and Windows' own files,
/// and a disk filled to the last byte breaks other programs. 1 GiB is the order of what Windows itself wants free
/// for updates and the page file to grow; it is under a quarter of the smallest model of the first-model ladder
/// that a card or 8 GB of memory runs (Gemma 4 E2B, 2.8 GB) and does not push such a machine off it.
pub const DISK_HEADROOM_BYTES: u64 = 1 << 30;

/// Bytes of free space a download of `size` bytes needs when `partial` bytes of it are already on disk.
pub fn disk_need(size: u64, partial: u64) -> u64 {
    size.saturating_sub(partial) + DISK_HEADROOM_BYTES
}

/// Whether the download fits: free space at least [`disk_need`] (exactly at the bound fits).
pub fn fits_disk(free: u64, size: u64, partial: u64) -> bool {
    free >= disk_need(size, partial)
}

/// A model that did not fit the free disk space, shown in the wizard and under the list of models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskShort {
    /// The model that does not fit: the recommended one, or the one the user chose.
    pub model: String,
    pub need_bytes: u64,
    pub free_bytes: u64,
    /// The lighter model the program took instead; `None` when none fits (nothing is downloaded) or the model was the
    /// user's own choice (the program does not replace the user's choice).
    pub taken: Option<String>,
}

/// The first of `lighter` (lightest last, as the first-model ladder goes down) whose download fits `free`;
/// `size_partial` gives the file size and the bytes already on disk of a model.
pub fn lighter_that_fits(lighter: &[&str], free: u64, size_partial: &dyn Fn(&str) -> (u64, u64)) -> Option<String> {
    lighter.iter().find(|id| {
        let (size, partial) = size_partial(id);
        fits_disk(free, size, partial)
    })
    .map(|id| id.to_string())
}

/// What the program knows when it decides whether to offer a new recommendation.
#[derive(Debug, Clone, Copy)]
pub struct OfferInputs<'a> {
    /// The first run is ready (a model is in use).
    pub ready: bool,
    /// The user chose a model himself: the offer never touches the user's choice.
    pub user_chose: bool,
    /// The model in use now.
    pub in_use: Option<&'a str>,
    /// The recommendation now.
    pub recommended: Option<&'a str>,
    /// The recommendation the program last saw in use (kept in the settings).
    pub seen: Option<&'a str>,
    /// The recommendation the user answered «Not now» to (kept in the settings).
    pub dismissed: Option<&'a str>,
}

/// The new recommendation to offer: the program runs the model it recommended before, the recommendation for this
/// computer is another one now (a new version of the program, new speed results), the user did not choose a model
/// himself and did not say «Not now» to this recommendation.
pub fn switch_offer(i: OfferInputs) -> Option<String> {
    let (rec, seen) = (i.recommended?, i.seen?);
    let show = i.ready && !i.user_chose && rec != seen && i.in_use == Some(seen) && i.dismissed != Some(rec);
    show.then(|| rec.to_string())
}

/// The recommendation to remember as seen: the one in use while the program chooses by itself; otherwise the
/// remembered one stays.
pub fn seen_after(i: OfferInputs) -> Option<String> {
    match (i.ready, i.user_chose, i.in_use, i.recommended) {
        (true, false, Some(used), Some(rec)) if used == rec => Some(rec.to_string()),
        _ => i.seen.map(str::to_string),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    #[test]
    fn the_disk_needs_the_rest_of_the_file_and_the_headroom() {
        assert_eq!(disk_need(4 * GIB, 0), 5 * GIB);
        assert_eq!(disk_need(4 * GIB, 3 * GIB), 2 * GIB);
        assert!(fits_disk(5 * GIB, 4 * GIB, 0), "exactly at the bound fits");
        assert!(!fits_disk(5 * GIB - 1, 4 * GIB, 0));
    }

    #[test]
    fn the_lighter_model_is_the_first_that_fits() {
        let sizes = |id: &str| match id {
            "e2b" => (3 * GIB, 0),
            "q17" => (GIB, 0),
            _ => (GIB / 2, 0),
        };
        assert_eq!(lighter_that_fits(&["e2b", "q17", "g1"], 4 * GIB, &sizes).as_deref(), Some("e2b"));
        assert_eq!(lighter_that_fits(&["e2b", "q17", "g1"], 3 * GIB, &sizes).as_deref(), Some("q17"));
        assert_eq!(lighter_that_fits(&["e2b", "q17", "g1"], GIB, &sizes), None);
    }

    fn inputs<'a>(in_use: &'a str, rec: &'a str, seen: Option<&'a str>) -> OfferInputs<'a> {
        OfferInputs { ready: true, user_chose: false, in_use: Some(in_use), recommended: Some(rec), seen, dismissed: None }
    }

    #[test]
    fn a_new_recommendation_is_offered_once_over_the_old_one_in_use() {
        assert_eq!(switch_offer(inputs("e2b", "e4b", Some("e2b"))).as_deref(), Some("e4b"));
        // the same recommendation as before, nothing remembered yet, or another model in use: nothing
        assert_eq!(switch_offer(inputs("e4b", "e4b", Some("e4b"))), None);
        assert_eq!(switch_offer(inputs("e2b", "e4b", None)), None);
        assert_eq!(switch_offer(inputs("q17", "e4b", Some("e2b"))), None);
        // the user's own choice, the run not ready, or «Not now» to this recommendation: nothing
        assert_eq!(switch_offer(OfferInputs { user_chose: true, ..inputs("e2b", "e4b", Some("e2b")) }), None);
        assert_eq!(switch_offer(OfferInputs { ready: false, ..inputs("e2b", "e4b", Some("e2b")) }), None);
        assert_eq!(switch_offer(OfferInputs { dismissed: Some("e4b"), ..inputs("e2b", "e4b", Some("e2b")) }), None);
        // «Not now» to an older recommendation does not hide a newer one
        assert_eq!(switch_offer(OfferInputs { dismissed: Some("q17"), ..inputs("e2b", "e4b", Some("e2b")) }).as_deref(), Some("e4b"));
    }

    #[test]
    fn the_seen_recommendation_follows_the_model_in_use_only_while_the_program_chooses() {
        assert_eq!(seen_after(inputs("e4b", "e4b", None)).as_deref(), Some("e4b"));
        assert_eq!(seen_after(inputs("e2b", "e4b", Some("e2b"))).as_deref(), Some("e2b"));
        assert_eq!(seen_after(OfferInputs { user_chose: true, ..inputs("e4b", "e4b", Some("e2b")) }).as_deref(), Some("e2b"));
        assert_eq!(seen_after(OfferInputs { ready: false, ..inputs("e4b", "e4b", None) }), None);
    }
}
