//! Recognition of an AI agent's prompt on terminal screens captured from the live programs
//! (`tests/screens/README.md`), and the path from the screen to a suggestion request.

use std::path::PathBuf;

use writepilot_core::agent::{Agent, AgentPrompt, Screen, detect};
use writepilot_core::keys::Command;
use writepilot_core::suggest::{Effect, Field, Settings, Silence, Suggester};

const TYPED: &str = "please write a short note to the team about the";

/// A sample: the `#cursor <row> <column>` line, then the screen.
fn sample(name: &str) -> Screen {
    let path: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests", "screens", &format!("{name}.txt")].iter().collect();
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let (head, body) = text.split_once('\n').expect("a cursor line and a screen");
    let nums: Vec<usize> = head.strip_prefix("#cursor ").expect("#cursor line").split(' ').map(|n| n.parse().unwrap()).collect();
    let mut lines: Vec<String> = body.split('\n').map(str::to_string).collect();
    if lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    Screen { lines, cursor: Some((nums[0], nums[1])) }
}

fn prompt(agent: Agent, before: &str, after: &str) -> Option<AgentPrompt> {
    Some(AgentPrompt { agent, before: before.into(), after: after.into() })
}

#[test]
fn samples_with_the_cursor_in_an_agent_prompt() {
    let cases = [
        ("claude-empty", Agent::ClaudeCode, ""),
        ("claude-typed", Agent::ClaudeCode, TYPED),
        ("codex-empty", Agent::Codex, ""),
        ("codex-typed", Agent::Codex, TYPED),
        ("opencode-empty", Agent::OpenCode, ""),
        ("opencode-typed", Agent::OpenCode, TYPED),
        ("copilot-empty", Agent::CopilotCli, ""),
        ("copilot-typed", Agent::CopilotCli, TYPED),
        ("tmux-v-claude-shell-cursor-claude", Agent::ClaudeCode, TYPED),
        ("tmux-h-claude-shell-cursor-claude", Agent::ClaudeCode, "summarize the open issues and"),
    ];
    for (name, agent, before) in cases {
        assert_eq!(detect(&sample(name)), prompt(agent, before, ""), "{name}");
    }
}

#[test]
fn samples_without_an_agent_prompt_under_the_cursor() {
    for name in [
        "bash-typed",
        "bash-continuation",
        "pwsh-typed",
        "claude-trust-dialog",
        "tmux-v-claude-shell-cursor-shell",
        "tmux-h-claude-shell-cursor-shell",
        "bash-after-printed-claude",
    ] {
        assert_eq!(detect(&sample(name)), None, "{name}");
    }
}

#[test]
fn a_printed_agent_screen_with_the_cursor_in_a_shell_line_under_it() {
    let mut s = sample("claude-typed");
    s.lines.pop(); // the tmux status line
    s.lines.push("user@host:~/project$ cat screen.txt".into());
    s.lines.push("user@host:~/project$ ".into());
    s.cursor = Some((s.lines.len() - 1, 21));
    assert_eq!(detect(&s), None);
    // the cursor right under the bottom rule, in the shell
    let mut s = sample("claude-typed");
    s.lines.truncate(32);
    s.lines.push("$ please write".into());
    s.cursor = Some((32, 14));
    assert_eq!(detect(&s), None);
}

#[test]
fn a_claude_permission_menu_is_not_a_prompt() {
    let rule = "─".repeat(80);
    let screen = |rows: &[&str], cursor| Screen {
        lines: [" ▐▛███▛█   Claude Code v2.1.321", "", &rule]
            .into_iter()
            .chain(rows.iter().copied())
            .chain([rule.as_str(), "  ⏵⏵ auto mode on (shift+tab to cycle)"])
            .map(str::to_string)
            .collect(),
        cursor: Some(cursor),
    };
    let s = screen(&[" Do you want to proceed?", " ❯ 1. Yes", "   2. No"], (4, 3));
    assert_eq!(detect(&s), None);
    let s = screen(&["❯ 1. Yes", "  2. No, and tell Claude what to do differently"], (3, 2));
    assert_eq!(detect(&s), None);
    // the same frame with a prompt is one
    let s = screen(&["❯ fix the"], (3, 9));
    assert_eq!(detect(&s), prompt(Agent::ClaudeCode, "fix the", ""));
    // without the footer and the title it is not confirmed as Claude Code
    let rule = "─".repeat(80);
    let bare = Screen { lines: vec![rule.clone(), "❯ fix the".into(), rule, "done".into()], cursor: Some((1, 9)) };
    assert_eq!(detect(&bare), None);
    // a Codex-like prompt without its footer, model line or title neither
    let bare = Screen { lines: vec!["› fix the".into(), String::new(), "  some output".into()], cursor: Some((0, 9)) };
    assert_eq!(detect(&bare), None);
}

#[test]
fn no_cursor_or_a_cursor_off_the_screen() {
    let mut s = sample("claude-typed");
    s.cursor = None;
    assert_eq!(detect(&s), None);
    s.cursor = Some((s.lines.len(), 0));
    assert_eq!(detect(&s), None);
    s.cursor = Some((500, 3));
    assert_eq!(detect(&s), None);
}

#[test]
fn a_claude_prompt_of_several_rows_joins_wraps_with_a_space_and_breaks_with_a_newline() {
    // a 40-column screen: 38 columns of text after "❯ "
    let rule = "─".repeat(40);
    let first = "aaaa bbbb cccc dddd eeee ffff gggg hhh"; // 38 characters: reaches the right edge
    assert_eq!(first.chars().count(), 38);
    let lines: Vec<String> = [
        "Claude Code",
        &rule,
        &format!("❯ {first}"),
        "  iiii jjjj",
        "  second paragraph",
        &rule,
        "  ? for shortcuts",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let s = Screen { lines, cursor: Some((4, 18)) };
    assert_eq!(detect(&s), prompt(Agent::ClaudeCode, &format!("{first} iiii jjjj\nsecond paragraph"), ""));
    // the cursor at the start of the wrapped row: the wrap space is before it
    let s = Screen { cursor: Some((3, 2)), ..s };
    assert_eq!(detect(&s), prompt(Agent::ClaudeCode, &format!("{first} "), "iiii jjjj\nsecond paragraph"));
}

#[test]
fn the_cursor_inside_typed_text_splits_it() {
    let mut s = sample("claude-typed");
    s.cursor = Some((30, 2 + "please ".len()));
    assert_eq!(detect(&s), prompt(Agent::ClaudeCode, "please ", "write a short note to the team about the"));
    let mut s = sample("codex-typed");
    s.cursor = Some((29, 2 + "please write".len()));
    assert_eq!(detect(&s), prompt(Agent::Codex, "please write", " a short note to the team about the"));
    let mut s = sample("opencode-typed");
    s.cursor = Some((18, 26 + "please".len()));
    assert_eq!(detect(&s), prompt(Agent::OpenCode, "please", " write a short note to the team about the"));
    // in the tmux pane the text right of the cursor stops at the divider
    let mut s = sample("tmux-v-claude-shell-cursor-claude");
    s.cursor = Some((30, 2 + "please write a short note".len()));
    assert_eq!(detect(&s), prompt(Agent::ClaudeCode, "please write a short note", " to the team about the"));
}

#[test]
fn from_text_with_crlf_and_the_cursor_in_the_last_row() {
    let raw = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/screens/codex-typed.txt")).unwrap();
    let body = raw.split_once('\n').unwrap().1.trim_end_matches('\n');
    // the prompt row made the last one, as a console buffer ends at the cursor
    let rows: Vec<&str> = body.split('\n').collect();
    let mut text = rows.join("\r\n");
    text.push_str("\r\n› please write a short");
    let caret = text.chars().count();
    let s = Screen::from_text(&text, caret);
    assert_eq!(s.cursor, Some((rows.len(), "› please write a short".chars().count())));
    assert!(s.lines.iter().all(|l| !l.contains('\r')));
    // no footer under it, but "OpenAI Codex" above confirms
    assert_eq!(detect(&s), prompt(Agent::Codex, "please write a short", ""));
}

const TERMINAL: &str = "WindowsTerminal.exe";

fn requests(fx: &[Effect]) -> usize {
    fx.iter().filter(|e| matches!(e, Effect::Request { .. })).count()
}

#[test]
fn an_agent_prompt_in_windows_terminal_gets_a_suggestion_a_shell_only_by_force() {
    let p = detect(&sample("claude-typed")).expect("claude prompt");
    let mut f = Field::text(TERMINAL, 1, &p.before, &p.after);
    f.agent_prompt = true;
    let mut s = Suggester::new(Settings::default());
    let fx = s.on_field(f, 1000);
    assert_eq!(s.silence(), None);
    assert_eq!(requests(&fx), 1);
    let req = fx.iter().find_map(|e| match e {
        Effect::Request { prompt, .. } => Some(prompt.clone()),
        _ => None,
    });
    assert_eq!(req.unwrap().typed, TYPED, "the request continues the agent's prompt, not the screen");

    let shell = sample("bash-typed");
    assert_eq!(detect(&shell), None);
    let f = Field::text(TERMINAL, 2, &shell.lines[0], "");
    let mut s = Suggester::new(Settings::default());
    let fx = s.on_field(f, 1000);
    assert_eq!(s.silence(), Some(Silence::Terminal));
    assert_eq!(requests(&fx), 0);
    let fx = s.on_command(Command::Force, 1100);
    assert_eq!(requests(&fx), 1, "the force key asks in a plain command line");
}

/// The sample as the classic console gives it through UI Automation: every row padded with spaces to `width`, rows
/// joined by `\r\n` except after a row that filled the width; and the caret's character offset in that text.
fn console_text(name: &str, width: usize) -> (String, usize) {
    let screen = sample(name);
    let (row, col) = screen.cursor.unwrap();
    let mut text = String::new();
    let mut caret = 0;
    for (i, line) in screen.lines.iter().enumerate() {
        let n = line.chars().count();
        assert!(n <= width, "{name}: row {i} is wider than {width}");
        if i == row {
            caret = text.chars().count() + col;
        }
        text.push_str(line);
        text.push_str(&" ".repeat(width - n));
        if n < width && i + 1 < screen.lines.len() {
            text.push_str("\r\n");
        }
    }
    (text, caret)
}

#[test]
fn a_console_buffer_with_full_width_rows_joined_is_laid_out_by_its_width() {
    let (text, caret) = console_text("claude-typed", 120);
    // the rules of Claude Code fill the width: the rule above the prompt and the prompt row come as one line
    let joined = Screen::from_text(&text, caret);
    assert_eq!(joined.cursor, Some((29, 169)), "as read from a real terminal");
    assert_eq!(detect(&joined), None, "joined rows are not recognized");
    for width in [None, Some(120)] {
        let screen = Screen::from_console_text(&text, caret, width);
        assert_eq!(screen.cursor, Some((30, 49)), "{width:?}");
        assert_eq!(screen.lines.len(), sample("claude-typed").lines.len());
        assert_eq!(screen.lines[30].trim_end(), "❯\u{a0}please write a short note to the team about the");
        assert_eq!(detect(&screen), prompt(Agent::ClaudeCode, TYPED, ""), "{width:?}");
    }
    // and the suggestion request comes as for the sample
    let p = detect(&Screen::from_console_text(&text, caret, None)).unwrap();
    let mut f = Field::text("conhost.exe", 1, &p.before, &p.after);
    f.agent_prompt = true;
    let mut s = Suggester::new(Settings::default());
    let fx = s.on_field(f, 1000);
    assert_eq!(s.silence(), None);
    assert_eq!(requests(&fx), 1);
}

#[test]
fn the_caret_in_a_cut_line_lands_in_its_row() {
    // two full rows of 4 and a short one, the first two joined; caret in the second, at its end, on the third
    let text = "abcdefgh\r\nxy  ";
    let at = |caret| Screen::from_console_text(text, caret, None);
    assert_eq!(at(0).lines, vec!["abcd", "efgh", "xy  "]);
    assert_eq!(at(0).cursor, Some((0, 0)));
    assert_eq!(at(3).cursor, Some((0, 3)));
    assert_eq!(at(4).cursor, Some((1, 0)), "the first character of the second row");
    assert_eq!(at(6).cursor, Some((1, 2)));
    assert_eq!(at(8).cursor, Some((1, 4)), "right after a full row: at its end");
    assert_eq!(at(10).cursor, Some((2, 0)));
    assert_eq!(at(12).cursor, Some((2, 2)));
    assert_eq!(at(14).cursor, Some((2, 4)));
    // a given width wins over the guess
    assert_eq!(Screen::from_console_text(text, 6, Some(8)).cursor, Some((0, 6)));
}

#[test]
fn text_with_line_breaks_and_no_common_width_is_not_changed() {
    for (text, caret) in [("user@host:~/project$ ls -la", 27), ("a\r\nbc\r\nde", 8), ("PS C:\\> dir\nline two\nthird one here", 12), ("", 0)] {
        assert_eq!(Screen::from_console_text(text, caret, None), Screen::from_text(text, caret), "{text:?}");
    }
    // the padded samples of a shell: one line, the same row
    let (text, caret) = console_text("bash-typed", 120);
    let s = Screen::from_console_text(&text, caret, None);
    assert_eq!((s.lines.len(), s.cursor), (1, Some((0, 27))));
    assert_eq!(detect(&s), None);
}

/// The sample as Windows Terminal gives it: the rows joined by `\r\n`; `before` and `after` split at the cursor, as
/// the field reader hands them.
fn terminal_field(name: &str) -> Field {
    let screen = sample(name);
    let (row, col) = screen.cursor.unwrap();
    let mut before = String::new();
    let mut after = String::new();
    for (i, line) in screen.lines.iter().enumerate() {
        let sep = if i + 1 < screen.lines.len() { "\r\n" } else { "" };
        match i.cmp(&row) {
            std::cmp::Ordering::Less => before.push_str(&format!("{line}{sep}")),
            std::cmp::Ordering::Equal => {
                let split = line.char_indices().nth(col).map_or(line.len(), |(b, _)| b);
                before.push_str(&line[..split]);
                after.push_str(&format!("{}{sep}", &line[split..]));
            }
            std::cmp::Ordering::Greater => after.push_str(&format!("{line}{sep}")),
        }
    }
    Field::text(TERMINAL, 7, &before, &after)
}

#[test]
fn the_suggester_recognizes_an_agent_prompt_in_the_terminal_buffer_itself() {
    // before: no layer set Field::agent_prompt, so agents' prompts got suggestions only by force
    for name in ["claude-typed", "codex-typed", "opencode-typed", "copilot-typed", "tmux-v-claude-shell-cursor-claude"] {
        let mut s = Suggester::new(Settings::default());
        let fx = s.on_field(terminal_field(name), 1000);
        assert_eq!(s.silence(), None, "{name}");
        let typed = fx.iter().find_map(|e| match e {
            Effect::Request { prompt, .. } => Some(prompt.typed.clone()),
            _ => None,
        });
        assert_eq!(typed.as_deref(), Some(TYPED), "{name}: the request continues the agent's prompt");
    }
    for name in ["bash-typed", "pwsh-typed", "claude-trust-dialog", "tmux-v-claude-shell-cursor-shell", "bash-after-printed-claude"] {
        let mut s = Suggester::new(Settings::default());
        let fx = s.on_field(terminal_field(name), 1000);
        assert_eq!(s.silence(), Some(Silence::Terminal), "{name}");
        assert_eq!(requests(&fx), 0, "{name}");
    }
    // the classic console: rows padded to the width, full rows joined
    let (text, caret) = console_text("claude-typed", 120);
    let chars: Vec<char> = text.chars().collect();
    let f = Field::text("conhost.exe", 8, &chars[..caret].iter().collect::<String>(), &chars[caret..].iter().collect::<String>());
    let mut s = Suggester::new(Settings::default());
    s.on_field(f, 1000);
    assert_eq!(s.silence(), None, "conhost");
    // only in a terminal: the same text in another app is plain text
    let mut f = terminal_field("claude-typed");
    f.app = "notepad.exe".into();
    let mut s = Suggester::new(Settings::default());
    let fx = s.on_field(f, 1000);
    let typed = fx.iter().find_map(|e| match e {
        Effect::Request { prompt, .. } => Some(prompt.typed.clone()),
        _ => None,
    });
    assert_ne!(typed.as_deref(), Some(TYPED));
}
