//! Screen and clipboard context: what part of the screen to capture, which recognizer languages to use,
//! the text taken from the recognized lines, when to capture and the «recognizing» sign for the tray icon, and the
//! clipboard text that may go into a request.
//!
//! The text visible around the field is read briefly with on-device text recognition; screenshots are never stored or sent anywhere; windows of password managers are not in them; «Use
//! clipboard for context» is off by default and the clipboard is read in memory only. This module
//! knows nothing about files or Windows: the system layer takes the picture, paints the masks, runs
//! `Windows.Media.Ocr` and reads the clipboard; everything it decides by is here.
//!
//! Coordinates are physical screen pixels (one rule of coordinates).

use crate::apps::{AppClass, app_key, classify};
use crate::rules::AppRule;
use crate::suggest::Field;

/// A rectangle in physical screen pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    /// The common part of two rectangles; `None` when they do not overlap.
    pub fn intersect(&self, other: &Rect) -> Option<Rect> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let r = Rect { x, y, w: self.right().min(other.right()) - x, h: self.bottom().min(other.bottom()) - y };
        (!r.is_empty()).then_some(r)
    }

    /// Twice the centre point (kept in whole pixels without rounding).
    fn centre2(&self) -> (i64, i64) {
        (2 * self.x as i64 + self.w as i64, 2 * self.y as i64 + self.h as i64)
    }

    /// Whether a point given doubled (as [`Rect::centre2`]) lies inside.
    fn contains2(&self, (px, py): (i64, i64)) -> bool {
        px >= 2 * self.x as i64 && px < 2 * self.right() as i64 && py >= 2 * self.y as i64 && py < 2 * self.bottom() as i64
    }
}

/// Widest capture around the field.
pub const CAPTURE_MAX_W: i32 = 1600;
/// Tallest capture around the field.
pub const CAPTURE_MAX_H: i32 = 1000;
/// At most this much of the capture lies below the field; the rest is above it (in a chat or a mail the text the user
/// answers stands above the field).
pub const CAPTURE_BELOW: i32 = 200;
/// Largest picture side `Windows.Media.Ocr` accepts (`OcrEngine.MaxImageDimension`).
pub const OCR_MAX_DIMENSION: i32 = 10_000;

/// A top-level window: its identity, its executable (path or name) and its rectangle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub id: u64,
    pub app: String,
    pub rect: Rect,
}

/// What the system layer captures and how.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturePlan {
    /// The part of the screen to capture.
    pub area: Rect,
    /// Rectangles in the coordinates of `area` (its top left corner is 0, 0) to paint over before recognition: every
    /// window above the target that overlaps the area. Only the target window is recognized, so windows of password
    /// managers, pop-ups and WritePilot's own windows never reach the recognizer.
    pub masks: Vec<Rect>,
    /// Enlarge the picture this many times before recognition: small text enlarged twice is read 0.95–1.00 instead of
    /// 0.61–0.92 of the words (measured).
    pub scale: u32,
}

/// The windows above the target as the system layer listed them, and whether the list is whole.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Above {
    /// Nearest to the target first.
    pub windows: Vec<Window>,
    /// The walk up the z-order reached its top without an error and every window that can cover the target has its
    /// rectangle. `false` when a step of the walk failed, the walk hit its limit, or a shown window gave no rectangle:
    /// such a window could cover the field and no mask would hide it.
    pub complete: bool,
}

/// [`plan_capture`] over a listed [`Above`]: `None` when the list is not whole, so no frame is taken and no text of
/// it reaches a request.
pub fn plan_capture_over(target: &Window, field: Rect, monitor: Rect, above: &Above) -> Option<CapturePlan> {
    if !above.complete {
        return None;
    }
    plan_capture(target, field, monitor, &above.windows)
}

/// [`plan_capture_with`] with the recognizer limit [`OCR_MAX_DIMENSION`].
pub fn plan_capture(target: &Window, field: Rect, monitor: Rect, above: &[Window]) -> Option<CapturePlan> {
    plan_capture_with(target, field, monitor, above, OCR_MAX_DIMENSION)
}

/// The part of the screen around `field` to recognize: the target window on its monitor, at most [`CAPTURE_MAX_W`]
/// wide (centred on the field) and [`CAPTURE_MAX_H`] tall (at most [`CAPTURE_BELOW`] below the field, the rest
/// above), moved inside where it meets an edge. `None` for a password manager or a remote desktop, or when nothing of
/// the window is on the monitor. `max_dimension` is the recognizer's largest picture side.
pub fn plan_capture_with(target: &Window, field: Rect, monitor: Rect, above: &[Window], max_dimension: i32) -> Option<CapturePlan> {
    if matches!(classify(&target.app), AppClass::PasswordManager | AppClass::RemoteDesktop) {
        return None;
    }
    let visible = target.rect.intersect(&monitor)?;
    let w = visible.w.min(CAPTURE_MAX_W);
    let centre = field.x + field.w / 2;
    let x = (centre - w / 2).clamp(visible.x, visible.right() - w);
    let bottom = (field.bottom() + CAPTURE_BELOW).min(visible.bottom());
    let top = (bottom - CAPTURE_MAX_H).max(visible.y);
    let area = Rect { x, y: top, w, h: bottom - top };
    if area.is_empty() {
        return None;
    }
    let masks = above
        .iter()
        .filter(|win| win.id != target.id)
        .filter_map(|win| win.rect.intersect(&area))
        .map(|r| Rect { x: r.x - area.x, y: r.y - area.y, ..r })
        .collect();
    let scale = if 2 * area.w.max(area.h) <= max_dimension { 2 } else { 1 };
    Some(CapturePlan { area, masks, scale })
}

/// Primary subtags of languages written in Cyrillic.
const CYRILLIC_LANGUAGES: &[&str] = &["ru", "uk", "be", "bg", "sr", "kk", "mk"];

fn primary(tag: &str) -> String {
    tag.split(['-', '_']).next().unwrap_or("").to_lowercase()
}

/// The tag of `available` for language `wanted`: the same tag (any case) first, otherwise the first with the same
/// primary subtag (`ru` ~ `ru-RU`).
fn find_available<'a>(wanted: &str, available: &'a [String]) -> Option<&'a String> {
    let p = primary(wanted);
    available.iter().find(|a| a.eq_ignore_ascii_case(wanted)).or_else(|| available.iter().find(|a| primary(a) == p))
}

/// Recognizer languages for a capture, in the order to run them. One `Windows.Media.Ocr` recognizer reads one language
/// (measured): an English recognizer turns Russian into Latin garbage, while a Russian one reads mixed
/// Russian and English text without errors. So the first available Cyrillic language of `preferred` goes first, then
/// the first available other language of `preferred`, or an `en-*` of `available` when there is none.
///
/// `preferred`: the language of the app or site rule, then the languages of the keyboard layouts.
/// `available`: the tags the recognizer has on this machine. Nothing of `preferred` and no English available: the first
/// available tag, so recognition still runs. Nothing available: empty.
pub fn ocr_languages(preferred: &[String], available: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let cyrillic = |t: &str| CYRILLIC_LANGUAGES.contains(&primary(t).as_str());
    if let Some(t) = preferred.iter().filter(|p| cyrillic(p)).find_map(|p| find_available(p, available)) {
        out.push(t.clone());
    }
    let latin = preferred
        .iter()
        .filter(|p| !cyrillic(p))
        .find_map(|p| find_available(p, available))
        .or_else(|| available.iter().find(|a| primary(a) == "en"));
    if let Some(t) = latin
        && !out.contains(t)
    {
        out.push(t.clone());
    }
    if out.is_empty()
        && let Some(first) = available.first()
    {
        out.push(first.clone());
    }
    out
}

/// Below this share of words with Cyrillic letters, a text read by a Cyrillic recognizer is read again by a Latin one.
pub const LATIN_RERUN_SHARE: f64 = 0.35;

fn is_cyrillic(c: char) -> bool {
    matches!(c, '\u{0400}'..='\u{052F}')
}

/// After a pass of a Cyrillic recognizer: whether the text is really in a Latin-script language and must be read again
/// by the Latin recognizer. A Russian recognizer on an English text gives Latin words with single Cyrillic look-alikes
/// (`оп раде`); on a mixed Russian text most words are Cyrillic. Words are runs without spaces that hold a letter.
pub fn needs_latin_rerun(text: &str) -> bool {
    let words: Vec<&str> = text.split_whitespace().filter(|w| w.chars().any(char::is_alphabetic)).collect();
    if words.is_empty() {
        return false;
    }
    let cyrillic = words.iter().filter(|w| w.chars().any(is_cyrillic)).count();
    (cyrillic as f64) < LATIN_RERUN_SHARE * words.len() as f64
}

/// One line the recognizer found, in screen coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OcrLine {
    pub text: String,
    pub rect: Rect,
}

/// Squared distance from a doubled point to a rectangle (in doubled pixels).
fn distance2(rect: &Rect, (px, py): (i64, i64)) -> i64 {
    let (x0, x1, y0, y1) = (2 * rect.x as i64, 2 * rect.right() as i64, 2 * rect.y as i64, 2 * rect.bottom() as i64);
    let dx = (x0 - px).max(0).max(px - x1);
    let dy = (y0 - py).max(0).max(py - y1);
    dx * dx + dy * dy
}

/// The screen context from recognized lines. Empty lines and lines whose middle lies inside the field are dropped
/// (the field's text is in the request anyway). Of the rest, the lines nearest to the field (from the middle of a line
/// to the field's rectangle) are taken while their characters, with one line break between two lines, stay within
/// `budget` (normally [`crate::prompt::MAX_SCREEN_CHARS`]). They come out in reading order: top to bottom, and left to
/// right within one row of the screen (lines whose vertical middles fall inside the first line of the row).
pub fn screen_text(lines: &[OcrLine], field: Rect, budget: usize) -> String {
    let mut near: Vec<(i64, &OcrLine, &str)> = lines
        .iter()
        .filter_map(|l| {
            let text = l.text.trim();
            let mid = l.rect.centre2();
            (!text.is_empty() && !field.contains2(mid)).then(|| (distance2(&field, mid), l, text))
        })
        .collect();
    near.sort_by_key(|(d, l, _)| (*d, l.rect.y, l.rect.x));
    let mut used = 0;
    let mut taken: Vec<(&OcrLine, &str)> = Vec::new();
    for (_, l, text) in near {
        let cost = text.chars().count() + usize::from(!taken.is_empty());
        if used + cost > budget {
            break;
        }
        used += cost;
        taken.push((l, text));
    }
    taken.sort_by_key(|(l, _)| (l.rect.centre2().1, l.rect.x));
    let mut rows: Vec<(Rect, Vec<(&OcrLine, &str)>)> = Vec::new();
    for (l, text) in taken {
        match rows.last_mut() {
            // sorted by middles, so a middle above the first line's bottom is inside it
            Some((first, row)) if l.rect.centre2().1 < 2 * first.bottom() as i64 => row.push((l, text)),
            _ => rows.push((l.rect, vec![(l, text)])),
        }
    }
    let mut out = Vec::new();
    for (_, mut row) in rows {
        row.sort_by_key(|(l, _)| l.rect.x);
        out.extend(row.into_iter().map(|(_, t)| t));
    }
    out.join("\n")
}

/// «Screen Recording» and «Use clipboard for context». Both are off by default: the first-run wizard turns the screen
/// on (its step can be skipped), the settings window turns it off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ContextSettings {
    pub screen: bool,
    pub clipboard: bool,
}

/// A new capture is not taken when the same app window is entered again this soon after the last one.
pub const RECAPTURE_MS: u64 = 2_000;
/// The «recognizing» sign goes off after this long even without a result, so a hung capture does not hold the icon.
pub const CAPTURE_TIMEOUT_MS: u64 = 3_000;

/// The screen text for a newly entered field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Capture {
    /// Capture and recognize; give the text back to [`ScreenContext::on_result`] with this ticket.
    Take { ticket: u64 },
    /// The same field of the same window was captured less than [`RECAPTURE_MS`] ago: its text, already current for
    /// this field.
    Reuse { text: String },
}

/// What the system layer does on entering a field.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Entered {
    pub capture: Option<Capture>,
    /// Read the clipboard now ([`clipboard_context`]).
    pub read_clipboard: bool,
}

/// A field and the frame it was captured in: the app, the site, the top-level window (its handle, as the system layer
/// gives it with the field) and the element. A frame belongs to one window and one field; whether two fields show the
/// same document cannot be told from them, so a frame is never lent to another window or another field.
type FieldKey = (String, Option<String>, u64, u64);

#[derive(Debug, Clone)]
struct Pending {
    ticket: u64,
    at: u64,
    field: FieldKey,
}

#[derive(Debug, Clone)]
struct Taken {
    field: FieldKey,
    text: String,
    at: u64,
}

/// When to capture the screen, which result belongs to the current field, and whether recognition is running (for
/// the tray icon). Time is the caller's clock in milliseconds, as in [`crate::suggest::Suggester`]. Text lives in
/// memory only.
#[derive(Debug, Clone, Default)]
pub struct ScreenContext {
    settings: ContextSettings,
    field: Option<FieldKey>,
    pending: Option<Pending>,
    last: Option<Taken>,
    text: String,
    next_ticket: u64,
}

impl ScreenContext {
    pub fn new(settings: ContextSettings) -> ScreenContext {
        ScreenContext { settings, ..ScreenContext::default() }
    }

    pub fn settings(&self) -> ContextSettings {
        self.settings
    }

    /// New settings. Turning the screen off forgets the screen text at once and drops a capture under way.
    pub fn set_settings(&mut self, settings: ContextSettings) {
        self.settings = settings;
        if !settings.screen {
            self.text.clear();
            self.last = None;
            self.pending = None;
        }
    }

    /// The focused field as the system layer read it, in the top-level window `window`, with its rule
    /// (`Settings::rule`). Only entering a field other than the current one (app, site, window, element) does anything: a capture when the screen context is on and the field
    /// is not a password, not in an excluded app, not in a password manager or a remote desktop and not in an app
    /// with higher rights; the clipboard under the same conditions when its option is on.
    pub fn on_field(&mut self, field: &Field, window: u64, rule: &AppRule, now: u64) -> Entered {
        let key = (app_key(&field.app), field.domain.clone(), window, field.element);
        if self.field.as_ref() == Some(&key) {
            return Entered::default();
        }
        self.field = Some(key.clone());
        self.pending = None;
        self.text.clear();
        let allowed = !field.password
            && !rule.excluded
            && !field.access.elevated
            && !matches!(classify(&field.app), AppClass::PasswordManager | AppClass::RemoteDesktop);
        let read_clipboard = allowed && self.settings.clipboard;
        if !allowed || !self.settings.screen {
            return Entered { capture: None, read_clipboard };
        }
        if let Some(last) = self.last.as_ref().filter(|l| l.field == key && now < l.at + RECAPTURE_MS) {
            self.text = last.text.clone();
            return Entered { capture: Some(Capture::Reuse { text: self.text.clone() }), read_clipboard };
        }
        self.next_ticket += 1;
        self.pending = Some(Pending { ticket: self.next_ticket, at: now, field: key });
        Entered { capture: Some(Capture::Take { ticket: self.next_ticket }), read_clipboard }
    }

    /// Focus left any text field: a capture under way no longer belongs anywhere.
    pub fn on_focus_lost(&mut self) {
        self.field = None;
        self.pending = None;
        self.text.clear();
    }

    /// The recognized text of a capture ([`screen_text`], at most [`crate::prompt::MAX_SCREEN_CHARS`] characters).
    /// `Some` with the text for the current field; `None` when the ticket is not the current capture (the field
    /// changed, the screen context was turned off): the text is dropped. Secrets the filter
    /// ([`crate::personal::secrets::redact`]) finds are cut out before the text is kept, reused or given to a request;
    /// the rest of the screen stays.
    pub fn on_result(&mut self, ticket: u64, text: String, _now: u64) -> Option<String> {
        let p = self.pending.take_if(|p| p.ticket == ticket)?;
        self.text = crate::personal::secrets::redact(&text).text;
        self.last = Some(Taken { field: p.field, text: self.text.clone(), at: p.at });
        Some(self.text.clone())
    }

    /// Recognition is running: between a capture request and its result, for at most [`CAPTURE_TIMEOUT_MS`]. The tray
    /// icon shows it.
    pub fn recognizing(&self, now: u64) -> bool {
        self.pending.as_ref().is_some_and(|p| now < p.at + CAPTURE_TIMEOUT_MS)
    }

    /// The screen text of the current field; Rewrite takes it into `RewriteContext::screen`.
    pub fn current(&self) -> &str {
        &self.text
    }
}

/// Most characters of the clipboard in a request.
pub const MAX_CLIPBOARD_CHARS: usize = 1000;

/// Marks password managers put on what they copy (Windows clipboard formats).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ClipboardFlags {
    /// `ExcludeClipboardContentFromMonitorProcessing` is present.
    pub exclude_from_monitoring: bool,
    /// `CanIncludeInClipboardHistory` is 0.
    pub no_history: bool,
    /// `CanUploadToCloudClipboard` is 0.
    pub no_cloud: bool,
    /// `Clipboard Viewer Ignore` is present.
    pub viewer_ignore: bool,
    /// One of the marks could not be read: its format was not registered or its value was not read. Whether a
    /// password manager marked the content is then unknown, and the content is treated as marked.
    pub unreadable: bool,
}

/// One clipboard mark as the system layer read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// The format name could not be registered (`RegisterClipboardFormatW` gave 0): whether the mark is there is
    /// not known.
    NotRegistered,
    /// The clipboard does not hold the format.
    Absent,
    /// The clipboard holds the format. For a DWORD mark: its value, or `None` when the data could not be read
    /// (`GetClipboardData`, `GlobalLock` failed, fewer than 4 bytes); a presence mark carries `None`.
    Present(Option<u32>),
}

impl ClipboardFlags {
    /// The flags from the four marks read: two marked by their presence (`ExcludeClipboardContentFromMonitorProcessing`,
    /// `Clipboard Viewer Ignore`) and two by a DWORD value of 0 (`CanIncludeInClipboardHistory`,
    /// `CanUploadToCloudClipboard`). A mark that was not registered, or a present DWORD mark whose value was not read,
    /// makes the content `unreadable`: a failed read is not taken for «no mark».
    pub fn from_marks(exclude_from_monitoring: Mark, history: Mark, cloud: Mark, viewer_ignore: Mark) -> ClipboardFlags {
        let present = |m: Mark| matches!(m, Mark::Present(_));
        let dword_zero = |m: Mark| m == Mark::Present(Some(0));
        let unread_dword = |m: Mark| matches!(m, Mark::NotRegistered | Mark::Present(None));
        ClipboardFlags {
            exclude_from_monitoring: present(exclude_from_monitoring),
            no_history: dword_zero(history),
            no_cloud: dword_zero(cloud),
            viewer_ignore: present(viewer_ignore),
            unreadable: exclude_from_monitoring == Mark::NotRegistered
                || viewer_ignore == Mark::NotRegistered
                || unread_dword(history)
                || unread_dword(cloud),
        }
    }

    /// Whether the content may not be read: a password manager marked it, or a mark could not be read.
    pub fn blocks(&self) -> bool {
        let ClipboardFlags { exclude_from_monitoring, no_history, no_cloud, viewer_ignore, unreadable } = *self;
        exclude_from_monitoring || no_history || no_cloud || viewer_ignore || unreadable
    }
}

const SECRET_PREFIXES: &[&str] = &["sk-", "ghp_", "github_pat_", "xox", "AKIA", "AIza", "-----BEGIN"];

/// How many characters of the clipboard the secret search looks at: the part that may go into a request and as much
/// again after it, so a key that starts inside the part and runs past its end is seen whole.
pub const CLIPBOARD_SECRET_WINDOW: usize = 2 * MAX_CLIPBOARD_CHARS;

/// The clipboard text that may go into a request: its first [`MAX_CLIPBOARD_CHARS`] characters, or `None` when a
/// password manager marked it or a mark could not be read ([`ClipboardFlags::blocks`]), it is empty, or it looks like
/// a secret: one «word» without spaces of 8 characters or more that holds a digit or a character other than a letter,
/// a text starting with a known key prefix (`sk-`, `ghp_`, `github_pat_`, `xox`, `AKIA`, `AIza`, `-----BEGIN`), or a
/// text in whose first [`CLIPBOARD_SECRET_WINDOW`] characters the filter of secrets
/// ([`crate::personal::secrets::redact`]) finds anything. A secret inside a phrase drops the whole clipboard, not just
/// the secret. The filter runs on that window only, never on the whole clipboard (up to 64 KiB), since
/// this runs in the loop that takes the keys.
pub fn clipboard_context(text: &str, flags: ClipboardFlags) -> Option<String> {
    if flags.blocks() {
        return None;
    }
    let t = text.trim();
    if t.is_empty() || SECRET_PREFIXES.iter().any(|p| t.starts_with(p)) {
        return None;
    }
    let one_word = !t.chars().any(char::is_whitespace);
    if one_word && t.chars().count() >= 8 && t.chars().any(|c| !c.is_alphabetic()) {
        return None;
    }
    let window = match t.char_indices().nth(CLIPBOARD_SECRET_WINDOW) {
        Some((end, _)) => &t[..end],
        None => t,
    };
    if crate::personal::secrets::redact(window).removed > 0 {
        return None;
    }
    Some(t.chars().take(MAX_CLIPBOARD_CHARS).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::suggest::RewriteAccess;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }
    fn win(id: u64, app: &str, r: Rect) -> Window {
        Window { id, app: app.into(), rect: r }
    }
    const MONITOR: Rect = Rect { x: 0, y: 0, w: 2560, h: 1440 };

    // --- what to capture ---

    #[test]
    fn capture_is_around_the_field_mostly_above_it() {
        let target = win(1, "Telegram.exe", rect(200, 40, 2200, 1360));
        let field = rect(400, 1250, 1000, 60);
        let p = plan_capture(&target, field, MONITOR, &[]).unwrap();
        // centred on the field (900), 1600 wide; 200 below the field (1310 + 200 > window bottom 1400: cut at 1400)
        assert_eq!(p.area, rect(200, 400, 1600, 1000));
        assert_eq!(p.scale, 2);
        assert!(p.masks.is_empty());
        // field in the middle of a tall window: exactly CAPTURE_BELOW below the field, the rest above
        let field = rect(1200, 1000, 400, 30);
        let p = plan_capture(&target, field, MONITOR, &[]).unwrap();
        assert_eq!(p.area.bottom(), 1030 + CAPTURE_BELOW);
        assert_eq!(p.area.h, CAPTURE_MAX_H);
        assert_eq!(p.area.x, 1400 - 800);
    }

    #[test]
    fn capture_moves_inside_at_edges() {
        let target = win(1, "chrome.exe", rect(-100, -50, 2800, 1600)); // larger than the monitor
        // field at the top edge of the monitor: area starts at the monitor top, at most CAPTURE_BELOW below the field
        let field = rect(10, 5, 300, 30);
        let p = plan_capture(&target, field, MONITOR, &[]).unwrap();
        assert_eq!(p.area.y, 0);
        assert_eq!(p.area.bottom(), 35 + CAPTURE_BELOW);
        assert!(p.area.bottom() - field.bottom() <= CAPTURE_BELOW);
        assert_eq!(p.area.x, 0, "moved right to the monitor edge");
        assert_eq!(p.area.w, CAPTURE_MAX_W);
        // field at the right edge: moved left so it stays on the monitor
        let p = plan_capture(&target, rect(2400, 800, 150, 30), MONITOR, &[]).unwrap();
        assert_eq!(p.area.right(), 2560);
        // small window: the whole window, never more
        let small = win(2, "notepad.exe", rect(100, 100, 500, 300));
        assert_eq!(plan_capture(&small, rect(120, 300, 400, 30), MONITOR, &[]).unwrap().area, rect(100, 100, 500, 300));
    }

    #[test]
    fn no_capture_of_password_managers_remote_desktops_or_off_screen_windows() {
        let field = rect(100, 100, 200, 30);
        assert_eq!(plan_capture(&win(1, r"C:\Apps\KeePassXC.exe", rect(0, 0, 800, 600)), field, MONITOR, &[]), None);
        assert_eq!(plan_capture(&win(1, "1Password.exe", rect(0, 0, 800, 600)), field, MONITOR, &[]), None);
        assert_eq!(plan_capture(&win(1, "mstsc.exe", rect(0, 0, 800, 600)), field, MONITOR, &[]), None);
        // the window is on another monitor
        assert_eq!(plan_capture(&win(1, "notepad.exe", rect(2560, 0, 800, 600)), rect(2600, 100, 200, 30), MONITOR, &[]), None);
    }

    #[test]
    fn windows_above_the_target_are_masked_within_the_area() {
        let target = win(1, "outlook.exe", rect(0, 0, 2560, 1440));
        let field = rect(800, 1000, 960, 200);
        let above = [
            // a password manager covering the top left corner of the area and beyond
            win(7, "KeePassXC.exe", rect(400, 100, 600, 400)),
            // WritePilot's suggestion window inside the area
            win(8, "writepilot.exe", rect(900, 980, 300, 24)),
            // a window outside the area: no mask
            win(9, "notepad.exe", rect(2300, 50, 200, 200)),
            // the target itself listed by mistake: no mask
            win(1, "outlook.exe", rect(0, 0, 2560, 1440)),
        ];
        let p = plan_capture(&target, field, MONITOR, &above).unwrap();
        assert_eq!(p.area, rect(480, 400, 1600, 1000));
        assert_eq!(p.masks, vec![rect(0, 0, 520, 100), rect(420, 580, 300, 24)]);
    }

    #[test]
    fn scale_two_only_within_the_recognizer_limit() {
        let target = win(1, "notepad.exe", rect(0, 0, 2560, 1440));
        let field = rect(100, 500, 300, 30);
        assert_eq!(plan_capture(&target, field, MONITOR, &[]).unwrap().scale, 2);
        assert_eq!(plan_capture_with(&target, field, MONITOR, &[], 3200).unwrap().scale, 2);
        assert_eq!(plan_capture_with(&target, field, MONITOR, &[], 3199).unwrap().scale, 1);
    }

    // --- which recognizer ---

    fn tags(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn cyrillic_first_then_latin_matched_by_primary_subtag() {
        let available = tags(&["de-DE", "en-US", "ru"]);
        assert_eq!(ocr_languages(&tags(&["en-US", "ru-RU"]), &available), tags(&["ru", "en-US"]));
        assert_eq!(ocr_languages(&tags(&["ru"]), &available), tags(&["ru", "en-US"]), "no Latin preferred: English");
        assert_eq!(ocr_languages(&tags(&["de", "en-GB"]), &available), tags(&["de-DE"]));
        assert_eq!(ocr_languages(&tags(&["uk-UA", "en"]), &available), tags(&["en-US"]), "Ukrainian is not installed");
        assert_eq!(ocr_languages(&[], &available), tags(&["en-US"]));
        assert_eq!(ocr_languages(&tags(&["ru"]), &[]), Vec::<String>::new());
        assert_eq!(ocr_languages(&tags(&["fr"]), &tags(&["ja-JP"])), tags(&["ja-JP"]), "nothing matches: still one");
        // an exact tag wins over a tag with the same primary subtag
        assert_eq!(ocr_languages(&tags(&["en-GB"]), &tags(&["en-US", "en-GB"])), tags(&["en-GB"]));
    }

    #[test]
    fn latin_rerun_by_the_share_of_cyrillic_words() {
        assert!(!needs_latin_rerun("Добрый день, коллеги. Отчёт за неделю готов, посмотрите его до пятницы."));
        assert!(needs_latin_rerun("The full report is on the shared drive, see оп раде four for the summary of the results."));
        assert!(!needs_latin_rerun("Обновил Visual Studio и настроил GitHub Actions, отчёт в Slack"));
        assert!(!needs_latin_rerun(""));
        assert!(!needs_latin_rerun("12 34 — !!"), "no words of letters");
    }

    // --- text from recognized lines ---

    fn line(text: &str, x: i32, y: i32, w: i32) -> OcrLine {
        OcrLine { text: text.into(), rect: rect(x, y, w, 20) }
    }

    #[test]
    fn screen_text_in_reading_order_without_the_field() {
        let field = rect(100, 500, 800, 40);
        let lines = [
            line("Anna: are we meeting today?", 100, 400, 300),
            line("10:42", 600, 402, 60),
            line("Me: yes, at five", 100, 440, 200),
            line("Hello An", 110, 510, 100), // inside the field
            line("   ", 100, 300, 50),
            line("Chats", 10, 10, 60),
        ];
        assert_eq!(screen_text(&lines, field, 2000), "Chats\nAnna: are we meeting today?\n10:42\nMe: yes, at five");
    }

    #[test]
    fn screen_text_keeps_the_nearest_lines_within_the_budget() {
        let field = rect(0, 1000, 800, 40);
        let lines = [line("far far away", 0, 0, 200), line("middle", 0, 500, 100), line("near", 0, 950, 100)];
        assert_eq!(screen_text(&lines, field, 11), "middle\nnear", "6 + 1 + 4 = 11");
        assert_eq!(screen_text(&lines, field, 10), "near");
        assert_eq!(screen_text(&lines, field, 3), "");
        assert_eq!(screen_text(&[], field, 100), "");
    }

    // --- when to capture ---

    fn field(app: &str, element: u64) -> Field {
        Field::text(app, element, "Hello", "")
    }
    /// The top-level window of the fields in these tests.
    const W: u64 = 0x1_0040;
    fn on() -> ScreenContext {
        ScreenContext::new(ContextSettings { screen: true, clipboard: false })
    }
    fn ticket(e: &Entered) -> u64 {
        match e.capture {
            Some(Capture::Take { ticket }) => ticket,
            ref other => panic!("expected a capture, got {other:?}"),
        }
    }

    #[test]
    fn settings_are_off_by_default_and_nothing_is_captured_then() {
        assert_eq!(ContextSettings::default(), ContextSettings { screen: false, clipboard: false });
        let mut s = ScreenContext::default();
        assert_eq!(s.on_field(&field("telegram.exe", 1), W, &AppRule::default(), 0), Entered::default());
        assert!(!s.recognizing(0));
    }

    #[test]
    fn capture_on_entering_a_field_and_result_for_it() {
        let mut s = on();
        let rule = AppRule::default();
        let e = s.on_field(&field("telegram.exe", 1), W, &rule, 1000);
        let t = ticket(&e);
        assert!(!e.read_clipboard);
        assert!(s.recognizing(1001));
        // the same field read again: nothing new
        assert_eq!(s.on_field(&field("telegram.exe", 1), W, &rule, 1040), Entered::default());
        assert_eq!(s.on_result(t, "Anna: hi".into(), 1100), Some("Anna: hi".into()));
        assert!(!s.recognizing(1100));
        assert_eq!(s.current(), "Anna: hi");
    }

    #[test]
    fn stale_ticket_is_dropped() {
        let mut s = on();
        let rule = AppRule::default();
        let t1 = ticket(&s.on_field(&field("telegram.exe", 1), W, &rule, 1000));
        let t2 = ticket(&s.on_field(&field("outlook.exe", 1), W, &rule, 1050));
        assert_eq!(s.on_result(t1, "chat text".into(), 1100), None);
        assert_eq!(s.current(), "");
        assert!(s.recognizing(1100), "the capture of the new field is still under way");
        assert_eq!(s.on_result(t2, "mail text".into(), 1200), Some("mail text".into()));
        assert_eq!(s.on_result(t2, "again".into(), 1300), None, "a ticket answers once");
        assert_eq!(s.current(), "mail text");
    }

    #[test]
    fn recognizing_goes_off_after_the_timeout() {
        let mut s = on();
        ticket(&s.on_field(&field("telegram.exe", 1), W, &AppRule::default(), 1000));
        assert!(s.recognizing(1000 + CAPTURE_TIMEOUT_MS - 1));
        assert!(!s.recognizing(1000 + CAPTURE_TIMEOUT_MS));
    }

    #[test]
    fn same_field_soon_again_reuses_the_last_text() {
        let mut s = on();
        let rule = AppRule::default();
        let t = ticket(&s.on_field(&field("telegram.exe", 1), W, &rule, 1000));
        s.on_result(t, "chat".into(), 1200);
        // focus leaves the field and comes back to it
        s.on_focus_lost();
        let e = s.on_field(&field("telegram.exe", 1), W, &rule, 1000 + RECAPTURE_MS - 1);
        assert_eq!(e.capture, Some(Capture::Reuse { text: "chat".into() }));
        assert_eq!(s.current(), "chat");
        assert!(!s.recognizing(2500));
        // later: a new capture
        let e = s.on_field(&field("telegram.exe", 3), W, &rule, 1000 + RECAPTURE_MS);
        ticket(&e);
        assert_eq!(s.current(), "", "the old text is not current while the new capture runs");
        // another app soon after: a new capture too
        let mut s = on();
        let t = ticket(&s.on_field(&field("telegram.exe", 1), W, &rule, 1000));
        s.on_result(t, "chat".into(), 1200);
        ticket(&s.on_field(&field("outlook.exe", 1), W, &rule, 1300));
    }

    #[test]
    fn the_same_field_is_captured_anew_from_the_moment_the_reuse_time_runs_out() {
        let rule = AppRule::default();
        let mut s = on();
        let t = ticket(&s.on_field(&field("telegram.exe", 1), W, &rule, 1000));
        s.on_result(t, "chat".into(), 1200);
        // the same window and the same element, entered again just before the time runs out: the text is reused
        s.on_focus_lost();
        let e = s.on_field(&field("telegram.exe", 1), W, &rule, 1000 + RECAPTURE_MS - 1);
        assert_eq!(e.capture, Some(Capture::Reuse { text: "chat".into() }));
        // the same window and the same element again, at the moment the time runs out: a new capture, no old text
        s.on_focus_lost();
        let e = s.on_field(&field("telegram.exe", 1), W, &rule, 1000 + RECAPTURE_MS);
        ticket(&e);
        assert_eq!(s.current(), "", "the old text is not current while the new capture runs");
        // and much later, too
        let mut s = on();
        let t = ticket(&s.on_field(&field("telegram.exe", 1), W, &rule, 1000));
        s.on_result(t, "chat".into(), 1200);
        s.on_focus_lost();
        ticket(&s.on_field(&field("telegram.exe", 1), W, &rule, 1000 + 10 * RECAPTURE_MS));
    }

    #[test]
    fn another_window_or_another_field_of_the_same_program_soon_after_is_captured_anew() {
        let rule = AppRule::default();
        // two documents of one program: two top-level windows, the same element id
        let mut s = on();
        let t = ticket(&s.on_field(&field("notepad.exe", 1), W, &rule, 1000));
        s.on_result(t, "first document".into(), 1100);
        let e = s.on_field(&field("notepad.exe", 1), W + 8, &rule, 1200);
        ticket(&e);
        assert_eq!(s.current(), "", "nothing of the other window is current");
        // two tabs of one site in one browser window: other elements
        let mut s = on();
        let tab = |element| Field { domain: Some("mail.example.com".into()), ..field("chrome.exe", element) };
        let t = ticket(&s.on_field(&tab(1), W, &rule, 1000));
        s.on_result(t, "letter one".into(), 1100);
        ticket(&s.on_field(&tab(2), W, &rule, 1200));
        assert_eq!(s.current(), "");
    }

    #[test]
    fn an_incomplete_list_of_windows_above_gives_no_frame() {
        let target = win(1, "telegram.exe", rect(0, 0, 1200, 900));
        let field = rect(100, 800, 600, 40);
        let cover = win(2, "keepass.exe", rect(50, 500, 400, 300));
        let whole = Above { windows: vec![cover.clone()], complete: true };
        assert_eq!(
            plan_capture_over(&target, field, MONITOR, &whole),
            plan_capture(&target, field, MONITOR, &whole.windows)
        );
        assert!(plan_capture_over(&target, field, MONITOR, &whole).is_some());
        for broken in [Above { windows: vec![cover], complete: false }, Above { windows: Vec::new(), complete: false }] {
            assert_eq!(plan_capture_over(&target, field, MONITOR, &broken), None, "{broken:?}");
        }
    }

    #[test]
    fn no_capture_in_password_fields_excluded_apps_password_managers_remote_desktops_elevated_apps() {
        let rule = AppRule::default();
        let cases = [
            (Field { password: true, ..field("chrome.exe", 1) }, rule.clone()),
            (field("telegram.exe", 2), AppRule { excluded: true, ..AppRule::default() }),
            (field("KeePassXC.exe", 3), rule.clone()),
            (field("mstsc.exe", 4), rule.clone()),
            (Field { access: RewriteAccess { elevated: true, ..RewriteAccess::default() }, ..field("regedit.exe", 5) }, rule.clone()),
        ];
        let mut s = ScreenContext::new(ContextSettings { screen: true, clipboard: true });
        for (i, (f, r)) in cases.iter().enumerate() {
            assert_eq!(s.on_field(f, W, r, 1000 + i as u64 * 10_000), Entered::default(), "case {i}");
            assert_eq!(s.current(), "");
        }
        // an allowed field after a captured one: the clipboard is read with the capture
        let e = s.on_field(&field("telegram.exe", 9), W, &rule, 100_000);
        ticket(&e);
        assert!(e.read_clipboard);
        // a password field right after a captured one in the same app: no reuse of its text
        let t = ticket(&s.on_field(&field("chrome.exe", 1), W, &rule, 200_000));
        s.on_result(t, "page".into(), 200_100);
        assert_eq!(s.on_field(&Field { password: true, ..field("chrome.exe", 2) }, W, &rule, 200_200), Entered::default());
        assert_eq!(s.current(), "");
    }

    #[test]
    fn turning_the_screen_off_forgets_the_text_at_once() {
        let mut s = on();
        let rule = AppRule::default();
        let t = ticket(&s.on_field(&field("telegram.exe", 1), W, &rule, 1000));
        s.on_result(t, "secret chat".into(), 1100);
        let t2 = ticket(&s.on_field(&field("outlook.exe", 1), W, &rule, 5000));
        s.set_settings(ContextSettings { screen: false, clipboard: false });
        assert_eq!(s.current(), "");
        assert!(!s.recognizing(5001));
        assert_eq!(s.on_result(t2, "mail".into(), 5100), None, "a capture under way is dropped");
        // on again: the last capture is not reused
        s.set_settings(ContextSettings { screen: true, clipboard: false });
        ticket(&s.on_field(&field("telegram.exe", 2), W, &rule, 5200));
        assert_eq!(s.current(), "");
    }

    #[test]
    fn focus_lost_drops_the_capture() {
        let mut s = on();
        let t = ticket(&s.on_field(&field("telegram.exe", 1), W, &AppRule::default(), 1000));
        s.on_focus_lost();
        assert!(!s.recognizing(1001));
        assert_eq!(s.on_result(t, "x".into(), 1100), None);
        ticket(&s.on_field(&field("telegram.exe", 1), W, &AppRule::default(), 9000));
    }

    // --- clipboard ---

    #[test]
    fn clipboard_marked_by_a_password_manager_or_looking_like_a_secret_is_not_used() {
        let none = ClipboardFlags::default();
        assert_eq!(clipboard_context("Meeting moved to Friday, room 4.", none), Some("Meeting moved to Friday, room 4.".into()));
        for flags in [
            ClipboardFlags { exclude_from_monitoring: true, ..none },
            ClipboardFlags { no_history: true, ..none },
            ClipboardFlags { no_cloud: true, ..none },
            ClipboardFlags { viewer_ignore: true, ..none },
        ] {
            assert_eq!(clipboard_context("Meeting moved to Friday", flags), None, "{flags:?}");
        }
        for secret in [
            "ghp_16C7e42F292c6912E7710c838347Ae178B4a",
            "sk-proj abc def",
            "github_pat_11ABCDEFG",
            "xoxb-1234-5678",
            "AKIAIOSFODNN7EXAMPLE",
            "AIzaSyD-example",
            "-----BEGIN OPENSSH PRIVATE KEY-----\nabc",
            "Tr0ub4dor&3",
            "  hunter2!x  ",
        ] {
            assert_eq!(clipboard_context(secret, none), None, "{secret:?}");
        }
        assert_eq!(clipboard_context("   \n", none), None);
        // a single ordinary word, a short code and a long text are fine
        assert_eq!(clipboard_context("Привет", none), Some("Привет".into()));
        assert_eq!(clipboard_context("Accessibility", none), Some("Accessibility".into()));
        assert_eq!(clipboard_context("a1b2", none), Some("a1b2".into()));
        let long = "слово ".repeat(400);
        assert_eq!(clipboard_context(&long, none).unwrap().chars().count(), MAX_CLIPBOARD_CHARS);
    }

    /// A synthetic GitHub token of the gitleaks form (`ghp_` and 36 characters); not a real key.
    const SYNTHETIC_TOKEN: &str = "ghp_Ht9fHS33pQhvU168IbgNu92mAysddAV4O9Qr";

    #[test]
    fn clipboard_with_a_secret_inside_a_phrase_is_not_used() {
        let none = ClipboardFlags::default();
        let phrase = format!("мой токен {SYNTHETIC_TOKEN} для репо");
        assert_eq!(clipboard_context(&phrase, none), None);
        assert_eq!(clipboard_context("Напоминаю, пароль: Qwerty123, не забудь.", none), None);
        assert_eq!(clipboard_context("my card 4892 8801 9373 8497 thanks", none), None);
        // a key that starts inside the part that would be sent and runs past its end
        let mut straddling = "слово ".repeat(MAX_CLIPBOARD_CHARS / 6);
        straddling.push_str("ключ ");
        straddling.push_str(SYNTHETIC_TOKEN);
        straddling.push_str(" дальше");
        assert!(straddling.chars().count() > MAX_CLIPBOARD_CHARS);
        assert_eq!(clipboard_context(&straddling, none), None);
        // the search stops at its window: a key far past it changes nothing of what may be sent
        let mut far = "слово ".repeat(CLIPBOARD_SECRET_WINDOW / 6 + 10);
        far.push_str(SYNTHETIC_TOKEN);
        assert_eq!(clipboard_context(&far, none).unwrap().chars().count(), MAX_CLIPBOARD_CHARS);
    }

    #[test]
    fn a_clipboard_mark_that_could_not_be_read_skips_the_clipboard() {
        use Mark::{Absent, NotRegistered, Present};
        let clean = ClipboardFlags::from_marks(Absent, Absent, Absent, Absent);
        assert_eq!(clean, ClipboardFlags::default());
        assert!(!clean.blocks());
        // DWORD marks that allow: a value other than 0
        assert!(!ClipboardFlags::from_marks(Absent, Present(Some(1)), Present(Some(1)), Absent).blocks());
        // marks set by a password manager
        assert!(ClipboardFlags::from_marks(Present(None), Absent, Absent, Absent).exclude_from_monitoring);
        assert!(ClipboardFlags::from_marks(Absent, Present(Some(0)), Absent, Absent).no_history);
        assert!(ClipboardFlags::from_marks(Absent, Absent, Present(Some(0)), Absent).no_cloud);
        assert!(ClipboardFlags::from_marks(Absent, Absent, Absent, Present(None)).viewer_ignore);
        // not read: the value of a present DWORD mark, or any format that was not registered
        for (i, flags) in [
            ClipboardFlags::from_marks(Absent, Present(None), Absent, Absent),
            ClipboardFlags::from_marks(Absent, Absent, Present(None), Absent),
            ClipboardFlags::from_marks(NotRegistered, Absent, Absent, Absent),
            ClipboardFlags::from_marks(Absent, NotRegistered, Absent, Absent),
            ClipboardFlags::from_marks(Absent, Absent, NotRegistered, Absent),
            ClipboardFlags::from_marks(Absent, Absent, Absent, NotRegistered),
        ]
        .into_iter()
        .enumerate()
        {
            assert!(flags.unreadable && flags.blocks(), "case {i}: {flags:?}");
            assert_eq!(clipboard_context("Meeting moved to Friday, room 4.", flags), None, "case {i}");
        }
    }

    #[test]
    fn secrets_are_cut_out_of_the_screen_text_before_it_is_kept_or_reused() {
        let mut s = on();
        let rule = AppRule::default();
        let t = ticket(&s.on_field(&field("telegram.exe", 1), W, &rule, 1000));
        let shown = format!("Anna: here is the token {SYNTHETIC_TOKEN}\nAnna: see you at five");
        let kept = s.on_result(t, shown, 1100).unwrap();
        assert!(!kept.contains(SYNTHETIC_TOKEN) && !kept.contains("Ht9fHS33"), "{kept}");
        assert!(kept.contains("see you at five"), "the rest of the screen stays: {kept}");
        assert_eq!(s.current(), kept);
    }
}
