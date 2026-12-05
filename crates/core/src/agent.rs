//! The prompt of an AI agent in a terminal: Claude Code, Codex, OpenCode, GitHub Copilot CLI.
//!
//! In a terminal suggestions come by themselves only while the user types in an AI agent's prompt; plain commands
//! get them only by the force key. The system layer reads the terminal's text — UI Automation
//! gives the whole buffer of Windows Terminal or the console and the caret position — builds a [`Screen`]
//! ([`Screen::from_console_text`], which lays the buffer out in rows of its width) and calls [`detect`]. On `Some` it sets [`crate::suggest::Field::agent_prompt`] and puts the text of the agent's prompt
//! ([`AgentPrompt::before`], [`AgentPrompt::after`]) into the field's `before` and `after`, not the whole screen.
//!
//! Recognition looks at the screen the way terminal multiplexer tools tell agents apart (they look for the agent's
//! own interface strings in the last lines of a pane): it finds the pane the cursor is in, the block of lines of the
//! agent's input around the cursor, and a confirming line of that agent's interface near the block. Without that
//! line a look-alike prompt (`> ` of a bash continuation, a menu `❯ 1. Yes`) is not an agent.
//!
//! 1. Pane: on the cursor row the nearest vertical bar to the left and to the right (`│ ┃ ║`, junctions `├ ┤ ┼`)
//!    is a pane divider if its column holds vertical box characters up and down to the screen edge, the tmux status
//!    line (last non-empty row, starting with `[`) or a junction or square corner. A column that ends in a rounded
//!    corner, a half block or a space belongs to the program's own drawing (an old Claude Code frame, OpenCode's
//!    `┃`). Only the columns between the dividers are looked at further.
//!    Zellij frames with rounded corners therefore count as a program's drawing: panes there are not told apart.
//! 2. Claude Code: a block of at most [`MAX_BLOCK_ROWS`] rows between two horizontal rules (or the top and bottom of
//!    a rounded frame), its first row starting with `❯` or `>`; text starting with a number and a dot is a menu.
//!    Confirmed by a Claude Code footer line in the 1–4 rows under the block or by `Claude Code` above it.
//! 3. Codex: a first row `› `, continuation rows indented by two spaces up to an empty row; confirmed by a Codex
//!    footer or model line in the 1–4 rows under the block, or by `OpenAI Codex` above it.
//! 4. OpenCode: rows with `┃` in one column, `╹` under them; confirmed by its footer in the 1–3 rows under `╹`. The
//!    last non-empty row of the block is the mode line (`Build · <model>`), not text.
//! 5. GitHub Copilot CLI: a row `❯ ` with `shift+tab switch mode` in the 1–3 rows under its block or `to mention
//!    files` in the row itself. Built from fragments of its screen, not from a live one: the rule is minimal.
//!
//! The text of the prompt: rows joined by a space where the previous row was wrapped by width (it reached the right
//! edge of the input area, or the next row's first word would not have fitted after it), by `\n` otherwise; spaces
//! at the end of rows dropped. An empty `before` empties `after` too: agents show a grey example in an empty prompt
//! (`Try "fix lint errors"`, `Ask Codex to do anything`), and in the text it cannot be told from typed words.

/// Most rows of an agent's input block.
pub const MAX_BLOCK_ROWS: usize = 12;

/// The visible text of a terminal and its cursor (row, column in characters, both from zero).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Screen {
    pub lines: Vec<String>,
    pub cursor: Option<(usize, usize)>,
}

impl Screen {
    /// Rows split at `\n` with `\r` removed; `caret` is a character offset into `text` (counting `\r`), `None`
    /// cursor when it is past the end.
    pub fn from_text(text: &str, caret: usize) -> Screen {
        let mut lines = vec![String::new()];
        let mut cursor = None;
        let (mut row, mut col) = (0, 0);
        let mut count = 0;
        for (i, ch) in text.chars().enumerate() {
            if i == caret {
                cursor = Some((row, col));
            }
            match ch {
                '\r' => {}
                '\n' => {
                    lines.push(String::new());
                    row += 1;
                    col = 0;
                }
                _ => {
                    lines[row].push(ch);
                    col += 1;
                }
            }
            count = i + 1;
        }
        if caret == count {
            cursor = Some((row, col));
        }
        Screen { lines, cursor }
    }

    /// The text of a console buffer as UI Automation gives it, laid out in rows of the buffer's width. The classic
    /// console pads every row with spaces to the width and gives a row that filled the width without a line break
    /// after it, so it comes joined with the next row; Claude Code draws its rules over the whole width. Lines longer
    /// than `width` are cut into rows of `width` characters and the cursor moves with them. `width` is the buffer
    /// width when the system layer knows it; `None` takes the most common line length when at least half of the
    /// lines have it (the padded rows), and otherwise leaves the lines as [`Screen::from_text`] gives them.
    pub fn from_console_text(text: &str, caret: usize, width: Option<usize>) -> Screen {
        let screen = Screen::from_text(text, caret);
        let Some(width) = width.or_else(|| padded_width(&screen.lines)).filter(|&w| w > 0) else {
            return screen;
        };
        let mut lines = Vec::new();
        let mut cursor = None;
        for (i, line) in screen.lines.iter().enumerate() {
            let chars: Vec<char> = line.chars().collect();
            if let Some((_, c)) = screen.cursor.filter(|&(r, _)| r == i) {
                // a cursor right after a full row stays at its end, as a console shows it before the next character
                let (row, col) = if c > 0 && c == chars.len() && c % width == 0 { (c / width - 1, width) } else { (c / width, c % width) };
                cursor = Some((lines.len() + row, col));
            }
            if chars.is_empty() {
                lines.push(String::new());
            }
            lines.extend(chars.chunks(width).map(|c| c.iter().collect::<String>()));
        }
        Screen { lines, cursor }
    }
}

/// The most common length of `lines` when at least half of them have it; of equally common lengths the shortest
/// (joined rows are whole multiples of the width).
fn padded_width(lines: &[String]) -> Option<usize> {
    let mut counts: std::collections::BTreeMap<usize, usize> = std::collections::BTreeMap::new();
    for l in lines {
        *counts.entry(l.chars().count()).or_default() += 1;
    }
    let (&width, &n) = counts.iter().max_by_key(|&(w, n)| (*n, std::cmp::Reverse(*w)))?;
    (2 * n >= lines.len()).then_some(width)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    ClaudeCode,
    Codex,
    OpenCode,
    CopilotCli,
}

/// The agent whose prompt the cursor is in and the text of that prompt around the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPrompt {
    pub agent: Agent,
    pub before: String,
    pub after: String,
}

/// Bars a pane divider is drawn with on the cursor row.
const DIVIDER_BARS: &[char] = &['│', '┃', '║', '├', '┤', '┼'];
/// Characters a divider column goes on through.
const DIVIDER_RUN: &[char] = &['│', '┃', '║'];
/// Characters a divider column may end in (junctions and square corners).
const DIVIDER_ENDS: &[char] = &['┬', '┴', '┼', '├', '┤', '┌', '┐', '└', '┘', '┳', '┻', '╋', '┣', '┫', '┏', '┓', '┗', '┛'];

const CLAUDE_FOOTER: &[&str] = &[
    "shift+tab to cycle",
    "? for shortcuts",
    "esc to interrupt",
    "accept edits",
    "plan mode",
    "bypass permissions",
    "auto mode",
    "-- INSERT --",
    "-- NORMAL --",
];
const CODEX_FOOTER: &[&str] = &["? for shortcuts", "context left", "esc to interrupt", "tab to queue", "⏎ send"];
const CODEX_EFFORTS: &[&str] = &["minimal", "low", "medium", "high", "xhigh"];
const OPENCODE_FOOTER: &[&str] = &["ctrl+p commands", "tab agents", "ctrl+t variants"];

type Row = Vec<char>;

fn text(row: &[char]) -> String {
    row.iter().collect()
}

fn contains(row: &[char], needle: &str) -> bool {
    text(row).contains(needle)
}

fn is_blank(row: &[char]) -> bool {
    row.iter().all(|c| c.is_whitespace())
}

/// The prompt of an AI agent the cursor is in, if any (rules in the module comment).
pub fn detect(screen: &Screen) -> Option<AgentPrompt> {
    let (row, col) = screen.cursor?;
    let grid: Vec<Row> = screen.lines.iter().map(|l| l.chars().collect()).collect();
    if row >= grid.len() {
        return None;
    }
    let width = grid.iter().map(Vec::len).max().unwrap_or(0);
    let status = grid.iter().rposition(|r| !is_blank(r)).filter(|&i| grid[i].first() == Some(&'['));
    let divider = |c: usize| is_divider(&grid, row, c, status);
    let left = (0..col.min(grid[row].len())).rev().find(|&c| DIVIDER_BARS.contains(&grid[row][c]) && divider(c));
    let right = (col..grid[row].len()).find(|&c| DIVIDER_BARS.contains(&grid[row][c]) && divider(c));
    let lo = left.map_or(0, |c| c + 1);
    let hi = right.unwrap_or(width);
    let pane: Vec<Row> = grid.iter().map(|r| r.get(lo..hi.min(r.len())).unwrap_or(&[]).to_vec()).collect();
    let area = Area { rows: &pane, row, col: col - lo, width: hi - lo };
    let input = claude(&area).or_else(|| codex(&area)).or_else(|| opencode(&area)).or_else(|| copilot(&area))?;
    Some(input.prompt())
}

/// Whether column `c` is a pane divider through row `row` (rule 1 of the module comment).
fn is_divider(grid: &[Row], row: usize, c: usize, status: Option<usize>) -> bool {
    let reaches_end = |up: bool| {
        let mut r = row;
        loop {
            let next = if up { r.checked_sub(1) } else { Some(r + 1).filter(|&n| n < grid.len()) };
            let Some(n) = next else { return true };
            if Some(n) == status {
                return true;
            }
            r = n;
            match grid[n].get(c) {
                Some(ch) if DIVIDER_ENDS.contains(ch) => return true,
                Some(ch) if DIVIDER_RUN.contains(ch) => {}
                _ => return false,
            }
        }
    };
    reaches_end(true) && reaches_end(false)
}

/// The pane the cursor is in, cut to its columns; `row` and `col` are the cursor in it.
struct Area<'a> {
    rows: &'a [Row],
    row: usize,
    col: usize,
    width: usize,
}

impl Area<'_> {
    fn any_in(&self, from: usize, count: usize, needles: &[&str]) -> bool {
        self.rows.iter().skip(from).take(count).any(|r| needles.iter().any(|n| contains(r, n)))
    }

    fn above(&self, until: usize, needle: &str) -> bool {
        self.rows[..until].iter().any(|r| contains(r, needle))
    }
}

/// The rows of an agent's input as text, and the cursor in them.
struct Input {
    agent: Agent,
    /// Text of each row, without the prompt sign, frame, indent and trailing spaces.
    lines: Vec<String>,
    /// Width of the input area in characters, for telling a wrap from a line break.
    width: usize,
    /// Cursor: index into `lines`, character in that line.
    line: usize,
    col: usize,
}

impl Input {
    fn wrapped(&self, prev: &str, next: &str) -> bool {
        let len = prev.chars().count();
        let word = next.split_whitespace().next().map_or(0, |w| w.chars().count());
        len >= self.width || len + 1 + word > self.width
    }

    fn joined(&self, lines: &[String]) -> String {
        let mut out = String::new();
        for (i, l) in lines.iter().enumerate() {
            if i > 0 {
                out.push_str(if self.wrapped(&lines[i - 1], l) { " " } else { "\n" });
            }
            out.push_str(l);
        }
        out
    }

    fn prompt(self) -> AgentPrompt {
        let Some(cur) = self.lines.get(self.line) else {
            return AgentPrompt { agent: self.agent, before: String::new(), after: String::new() };
        };
        // separators are decided on whole rows, then the cursor row is split; spaces typed before the cursor stay
        let mut before = self.joined(&self.lines[..self.line]);
        if self.line > 0 {
            before.push_str(if self.wrapped(&self.lines[self.line - 1], cur) { " " } else { "\n" });
        }
        before.extend(cur.chars().take(self.col));
        before.extend(std::iter::repeat_n(' ', self.col.saturating_sub(cur.chars().count())));
        let mut after: String = cur.chars().skip(self.col).collect();
        if self.line + 1 < self.lines.len() {
            after.push_str(if self.wrapped(cur, &self.lines[self.line + 1]) { " " } else { "\n" });
            after.push_str(&self.joined(&self.lines[self.line + 1..]));
        }
        if before.is_empty() {
            after.clear();
        }
        AgentPrompt { agent: self.agent, before, after }
    }
}

/// After at most two spaces, an optional frame bar (and two more spaces), a prompt sign from `signs` followed by a
/// space (or a no-break space) or the end of the row: the column the text starts at, and whether the row is framed.
fn prompt_start(row: &[char], signs: &[char], frame: bool) -> Option<(usize, bool)> {
    let skip = |mut i: usize| {
        let start = i;
        while i < row.len() && row[i] == ' ' && i - start < 2 {
            i += 1;
        }
        i
    };
    let mut i = skip(0);
    let mut framed = false;
    if frame && row.get(i) == Some(&'│') {
        framed = true;
        i = skip(i + 1);
    }
    if !signs.contains(row.get(i)?) {
        return None;
    }
    // Claude Code puts a no-break space after its sign
    match row.get(i + 1) {
        None | Some(' ' | '\u{a0}') => Some((i + 2, framed)),
        _ => None,
    }
}

/// Text after the prompt sign that starts with digits and a dot: a numbered menu, not a prompt.
fn is_menu(row: &[char], start: usize) -> bool {
    let rest = row.get(start..).unwrap_or(&[]);
    let digits = rest.iter().take_while(|c| c.is_ascii_digit()).count();
    digits > 0 && rest.get(digits) == Some(&'.')
}

/// Text of a row of an input block from column `start`; on a continuation row an indent narrower than `start` is
/// dropped as well.
fn row_text(row: &[char], start: usize, framed: bool, continuation: bool) -> String {
    let from = if !continuation || row.iter().take(start).all(|c| *c == ' ' || *c == '│') {
        start.min(row.len())
    } else {
        row.iter().position(|c| *c != ' ').unwrap_or(row.len())
    };
    let mut s: String = row[from..].iter().collect::<String>().trim_end().to_string();
    if framed && s.ends_with('│') {
        s.pop();
        s = s.trim_end().to_string();
    }
    s
}

/// A horizontal rule: `─` at least 80 % of the non-space characters and at least 10 of them.
fn is_rule(row: &[char]) -> bool {
    let shown = row.iter().filter(|c| !c.is_whitespace()).count();
    let dashes = row.iter().filter(|c| **c == '─').count();
    dashes >= 10 && dashes * 5 >= shown * 4
}

fn is_frame(row: &[char], open: char, close: char) -> bool {
    let t = text(row);
    let t = t.trim();
    t.starts_with(open) && t.ends_with(close) && t.contains('─')
}

fn claude(a: &Area) -> Option<Input> {
    let rows = a.rows;
    let top = |r: &Row| is_rule(r) || is_frame(r, '╭', '╮');
    let bottom = |r: &Row| is_rule(r) || is_frame(r, '╰', '╯');
    if top(&rows[a.row]) || bottom(&rows[a.row]) {
        return None;
    }
    let mut first = a.row;
    while first > 0 && !top(&rows[first - 1]) {
        first -= 1;
        if a.row - first >= MAX_BLOCK_ROWS {
            return None;
        }
    }
    let rule_above = first.checked_sub(1)?;
    let mut end = a.row + 1;
    while end < rows.len() && !bottom(&rows[end]) {
        end += 1;
        if end - first > MAX_BLOCK_ROWS {
            return None;
        }
    }
    if end >= rows.len() {
        return None;
    }
    let (start, framed) = prompt_start(&rows[first], &['❯', '>'], true)?;
    if is_menu(&rows[first], start) {
        return None;
    }
    if !a.any_in(end + 1, 4, CLAUDE_FOOTER) && !a.above(rule_above, "Claude Code") {
        return None;
    }
    let right = if framed { rows[first].iter().rposition(|c| *c == '│').unwrap_or(a.width) } else { a.width };
    Some(Input {
        agent: Agent::ClaudeCode,
        lines: (first..end).map(|r| row_text(&rows[r], start, framed, r > first)).collect(),
        width: right.saturating_sub(start).max(1),
        line: a.row - first,
        col: a.col.saturating_sub(start),
    })
}

/// A block of a first row with prompt sign `sign` and rows indented by two spaces under it, up to an empty row;
/// the cursor row may be an empty last row of the block. Returns the first row, the end (exclusive) and the text
/// start column.
fn indented_block(a: &Area, sign: char) -> Option<(usize, usize, usize)> {
    let rows = a.rows;
    let indented = |r: &Row| r.len() > 2 && r[0] == ' ' && r[1] == ' ' && !is_blank(r);
    let mut first = a.row;
    let start = loop {
        if let Some((start, _)) = prompt_start(&rows[first], &[sign], false) {
            break start;
        }
        let blank_cursor_row = first == a.row && is_blank(&rows[first]);
        if first == 0 || a.row - first >= MAX_BLOCK_ROWS || !(indented(&rows[first]) || blank_cursor_row) {
            return None;
        }
        first -= 1;
    };
    if is_menu(&rows[first], start) {
        return None;
    }
    let mut end = first + 1;
    while end < rows.len() && indented(&rows[end]) && prompt_start(&rows[end], &[sign], false).is_none() {
        end += 1;
    }
    if end == a.row && is_blank(&rows[end]) {
        end += 1;
    }
    if a.row >= end || end - first > MAX_BLOCK_ROWS {
        return None;
    }
    Some((first, end, start))
}

/// `  <model> <effort>` or `  <model> <effort> · …`: the model line under Codex's prompt.
fn is_codex_model_line(row: &[char]) -> bool {
    if row.len() < 3 || row[0] != ' ' || row[1] != ' ' || row[2] == ' ' {
        return false;
    }
    let t = text(row);
    let words: Vec<&str> = t.split_whitespace().collect();
    words.len() >= 2 && CODEX_EFFORTS.contains(&words[1]) && (words.len() == 2 || words[2] == "·")
}

fn codex(a: &Area) -> Option<Input> {
    let (first, end, start) = indented_block(a, '›')?;
    let below = a.rows.iter().skip(end).take(4);
    let confirmed = a.any_in(end, 4, CODEX_FOOTER) || below.clone().any(|r| is_codex_model_line(r));
    if !confirmed && !a.above(first, "OpenAI Codex") {
        return None;
    }
    Some(Input {
        agent: Agent::Codex,
        lines: (first..end).map(|r| row_text(&a.rows[r], start, false, r > first)).collect(),
        width: a.width.saturating_sub(start).max(1),
        line: a.row - first,
        col: a.col.saturating_sub(start),
    })
}

fn opencode(a: &Area) -> Option<Input> {
    let rows = a.rows;
    let bar = rows[a.row].iter().position(|c| *c != ' ')?;
    let at = |r: usize, ch: char| rows.get(r).and_then(|row| row.get(bar)) == Some(&ch);
    if !at(a.row, '┃') {
        return None;
    }
    let mut first = a.row;
    while first > 0 && at(first - 1, '┃') {
        first -= 1;
    }
    let mut last = a.row;
    while at(last + 1, '┃') {
        last += 1;
    }
    if !at(last + 1, '╹') || !a.any_in(last + 2, 3, OPENCODE_FOOTER) {
        return None;
    }
    let start = bar + 3;
    let text_of = |r: usize| {
        let row = &rows[r];
        let spaces = row.iter().skip(bar + 1).take(2).take_while(|c| **c == ' ').count();
        row_text(row, bar + 1 + spaces, false, false)
    };
    let all: Vec<String> = (first..=last).map(text_of).collect();
    // the last non-empty row is the mode line; empty rows around the text are padding
    let mode = all.iter().rposition(|l| !l.is_empty());
    let body = &all[..mode.unwrap_or(0)];
    let from = body.iter().position(|l| !l.is_empty());
    let to = body.iter().rposition(|l| !l.is_empty());
    let (lines, line, col) = match (from, to) {
        (Some(from), Some(to)) => {
            let lines = body[from..=to].to_vec();
            let i = a.row - first;
            if i < from {
                (lines, 0, 0)
            } else if i > to {
                let n = lines.len() - 1;
                let c = lines[n].chars().count();
                (lines, n, c)
            } else {
                (lines, i - from, a.col.saturating_sub(start))
            }
        }
        _ => (Vec::new(), 0, 0),
    };
    Some(Input { agent: Agent::OpenCode, lines, width: a.width.saturating_sub(start).max(1), line, col })
}

fn copilot(a: &Area) -> Option<Input> {
    let (first, end, start) = indented_block(a, '❯')?;
    if !a.any_in(end, 3, &["shift+tab switch mode"]) && !contains(&a.rows[first], "to mention files") {
        return None;
    }
    Some(Input {
        agent: Agent::CopilotCli,
        lines: (first..end).map(|r| row_text(&a.rows[r], start, false, r > first)).collect(),
        width: a.width.saturating_sub(start).max(1),
        line: a.row - first,
        col: a.col.saturating_sub(start),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_text_drops_carriage_returns_and_counts_them_in_the_caret() {
        let s = Screen::from_text("a\r\nbc\r\nde", 8);
        assert_eq!(s.lines, vec!["a", "bc", "de"]);
        assert_eq!(s.cursor, Some((2, 1)));
        assert_eq!(Screen::from_text("a\r\nbc\r\nde", 9).cursor, Some((2, 2)), "caret at the very end");
        assert_eq!(Screen::from_text("a\r\nbc", 1).cursor, Some((0, 1)), "caret on the \\r is the end of the row");
        assert_eq!(Screen::from_text("a\nb", 4).cursor, None);
        assert_eq!(Screen::from_text("", 0), Screen { lines: vec![String::new()], cursor: Some((0, 0)) });
        assert_eq!(Screen::from_text("x\n", 2).cursor, Some((1, 0)));
    }

    #[test]
    fn rules_and_menus() {
        let row = |s: &str| s.chars().collect::<Row>();
        assert!(is_rule(&row(&"─".repeat(10))));
        assert!(!is_rule(&row(&"─".repeat(9))));
        assert!(is_rule(&row(&format!("{}│", "─".repeat(60)))));
        assert!(!is_rule(&row(&format!("{} some words here", "─".repeat(10)))));
        assert!(is_menu(&row("❯ 12. Yes"), 2));
        assert!(!is_menu(&row("❯ 12 apples"), 2));
        assert!(!is_menu(&row("❯ "), 2));
        assert_eq!(prompt_start(&row("❯"), &['❯'], false), Some((2, false)));
        assert_eq!(prompt_start(&row("│ > hi │"), &['>'], true), Some((4, true)));
        assert_eq!(prompt_start(&row("   ❯ x"), &['❯'], false), None, "at most two spaces before the sign");
        assert_eq!(prompt_start(&row("❯x"), &['❯'], false), None);
        assert_eq!(prompt_start(&row("❯\u{a0}hi"), &['❯'], false), Some((2, false)));
    }
}
