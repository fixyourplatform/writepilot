//! Rewrite instructions beside the executable. The release does not ship this mutable file: it is created once
//! from embedded defaults and reloaded before every action. Only exact legacy factory bytes are migrated;
//! portable updates and defaults migrations preserve the user's edits.

use std::sync::Mutex;

use serde_json::json;
use writepilot_core::rewrite::{Skills, skills};

use crate::host::App;
use crate::{lock, log_line};

pub fn load(app: &App) -> Skills {
    static LAST_DIAGNOSTIC: Mutex<Option<String>> = Mutex::new(None);
    let loaded = std::env::current_exe().ok().and_then(|path| path.parent().map(|dir| skills::load_or_create(&dir.join(skills::FILE_NAME))));
    let (selected, diagnostic) = match loaded {
        Some(loaded) => (loaded.skills, loaded.diagnostic),
        None => (Skills::default(), Some("skills.json location could not be resolved".into())),
    };
    let mut previous = lock(&LAST_DIAGNOSTIC);
    if *previous != diagnostic {
        log_line(app, json!({"event":"rewrite_skills", "has_diagnostic":diagnostic.is_some(), "reason":diagnostic}));
        *previous = diagnostic;
    }
    selected
}
