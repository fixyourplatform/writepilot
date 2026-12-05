//! A Rewrite at the caret in progress: what was captured, what the variant is made with and how far
//! it has come. The loop ([`crate::Orchestrator`]) drives it; the window only shows its events.

use writepilot_core::rewrite::reply::Reply;
use writepilot_core::rewrite::{self, Action, RewriteContext};
use writepilot_replace::Capture;

/// Where the variant is being made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Running {
    /// The local engine's request number.
    Local(u64),
    /// The cloud request number ([`crate::CloudRewriter`]).
    Cloud(u64),
}

pub(crate) struct Session {
    pub id: u64,
    pub revision: u64,
    pub ownership: Option<crate::RewriteOwnership>,
    pub capture: Capture,
    /// The field's app and site: the place Statistics count the rewritten words under.
    pub app: String,
    pub domain: Option<String>,
    pub ctx: RewriteContext,
    pub skills: rewrite::Skills,
    pub action: Action,
    pub protected_forms: Vec<(String, usize)>,
    /// The request making the variant; `None` once it ended.
    pub running: Option<Running>,
    /// The model's reply cleaned as it comes; the window gets only its clean pieces.
    pub reply: Reply,
    /// The clean variant so far; the whole variant once `done`.
    pub variant: String,
    pub done: bool,
    /// `Enter` came while the variant was still coming: it replaces the text as soon as it is complete.
    pub accept_pending: bool,
    /// The replacement was refused: the window shows why and keeps the variant for copying, and still takes `Enter`
    /// and `Tab` so they do not reach the application, but they no longer try to replace (until a new variant).
    pub refused: bool,
}

impl Session {
    pub fn new(
        capture: Capture,
        app: String,
        domain: Option<String>,
        ctx: RewriteContext,
    ) -> Session {
        static NEXT_SESSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Session {
            id: NEXT_SESSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            revision: 0,
            ownership: None,
            reply: Reply::new(&capture.selected),
            capture,
            app,
            domain,
            ctx,
            skills: rewrite::Skills::default(),
            action: Action::Improve,
            protected_forms: Vec::new(),
            running: None,
            variant: String::new(),
            done: false,
            accept_pending: false,
            refused: false,
        }
    }

    /// The engine request for `action` on the captured text, or why there is none.
    pub fn request(&self, action: &Action) -> Result<rewrite::RewriteRequest, String> {
        self.request_with_skills(action, &self.skills)
    }

    pub fn request_with_skills(&self, action: &Action, skills: &rewrite::Skills) -> Result<rewrite::RewriteRequest, String> {
        rewrite::build_with_skills(&self.capture.selected, action, &self.ctx, skills).map_err(|e| {
            match e {
                rewrite::RewriteError::Empty => "there is no text to rewrite",
                rewrite::RewriteError::TooLong => "the text is too long to rewrite at once",
                rewrite::RewriteError::BadInstruction => "the instruction is empty or too long",
            }
            .to_string()
        })
    }
}
