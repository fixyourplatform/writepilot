//! Personalization: what is recorded of the user's writing, how it is cleaned of secrets, the profile that
//! goes into the request, the default «Custom AI Instructions».
//!
//! - [`secrets`]: removal of passwords, keys and card numbers before anything is stored.
//! - [`record`]: which field visits give a sample to store, and its text.
//! - [`profile`]: «Personalize word choice» and the profile line built from stored texts.
//! - [`instructions`]: the default example of «Custom AI Instructions» by the system language.
//!
//! Storage itself (the encrypted database) is not here.

pub mod instructions;
pub mod profile;
pub mod record;
#[doc(hidden)]
pub mod samples;
pub mod secrets;

use crate::apps::app_key;

/// The key a recorded text and its settings belong to: the site if the field is on one, otherwise the app — the same
/// choice as [`crate::suggest::Settings::rule`]. A site is written in lower case without the final dot of a fully
/// qualified name, so `Mail.Google.com.` and `mail.google.com` are one scope.
pub fn scope(app: &str, domain: Option<&str>) -> String {
    match domain.map(site) {
        Some(d) if !d.is_empty() => d,
        _ => app_key(app),
    }
}

/// A domain as a scope: lower case, without the final dot.
pub fn site(domain: &str) -> String {
    domain.trim().trim_end_matches('.').to_lowercase()
}

#[cfg(test)]
mod tests;
