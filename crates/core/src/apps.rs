//! Which kind of application a process is, by its executable name. The kind decides the default
//! behaviour of suggestions; per-app settings change it on top.
//!
//! The lists name the supported applications; the password managers and the remote desktop client come from the
//! exclusion list of the previous version of the program.

use crate::rules::{RuleKey, site_key};

/// Default class of an application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppClass {
    Normal,
    /// Windows Terminal and the classic console: suggestions by themselves only in an AI agent's prompt.
    Terminal,
    /// VS Code, Cursor, Windsurf: off until the user adds the editor in settings.
    CodeEditor,
    /// Never read: password managers are ignored entirely.
    PasswordManager,
    /// Remote desktops and virtual machines are not supported.
    RemoteDesktop,
}

const TERMINALS: &[&str] = &["windowsterminal", "openconsole", "conhost", "cmd", "powershell", "pwsh", "wt"];
const CODE_EDITORS: &[&str] = &["code", "code - insiders", "cursor", "windsurf"];
const PASSWORD_MANAGERS: &[&str] = &["1password", "bitwarden", "keepass", "keepassxc"];
const REMOTE_DESKTOPS: &[&str] = &["mstsc", "msrdc", "vmconnect", "virtualboxvm", "vmware", "vmware-vmx", "citrix", "wfica32"];

/// Executable name without directory and `.exe`, lower case: the key of per-app settings.
pub fn app_key(exe: &str) -> String {
    let name = exe.rsplit(['\\', '/']).next().unwrap_or(exe);
    let lower = name.to_lowercase();
    lower.strip_suffix(".exe").map(str::to_string).unwrap_or(lower)
}

pub fn classify(exe: &str) -> AppClass {
    let key = app_key(exe);
    let is = |list: &[&str]| list.contains(&key.as_str());
    if is(PASSWORD_MANAGERS) {
        AppClass::PasswordManager
    } else if is(REMOTE_DESKTOPS) {
        AppClass::RemoteDesktop
    } else if is(TERMINALS) {
        AppClass::Terminal
    } else if is(CODE_EDITORS) {
        AppClass::CodeEditor
    } else {
        AppClass::Normal
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinApp {
    pub exe: &'static str,
    pub class: AppClass,
    pub locked: bool,
}

/// The same lists that classify runtime sources also describe built-in restrictions in Settings.
pub fn builtin_apps() -> impl Iterator<Item = BuiltinApp> {
    [
        (TERMINALS, AppClass::Terminal),
        (CODE_EDITORS, AppClass::CodeEditor),
        (PASSWORD_MANAGERS, AppClass::PasswordManager),
        (REMOTE_DESKTOPS, AppClass::RemoteDesktop),
    ]
    .into_iter()
    .flat_map(|(list, class)| {
        list.iter().map(move |exe| BuiltinApp {
            exe,
            class,
            locked: matches!(class, AppClass::PasswordManager | AppClass::RemoteDesktop),
        })
    })
}

pub fn builtin(exe: &str) -> Option<BuiltinApp> {
    let key = app_key(exe);
    builtin_apps().find(|entry| entry.exe == key)
}

/// Classes of the element Monaco, the editor of VS Code and its forks, types into: the hidden `textarea.inputarea`
/// (`textAreaEditContext.ts`) or, with the EditContext API, `div.native-edit-context` (`nativeEditContext.ts`).
/// Chromium gives an element's HTML classes as its UI Automation class name.
const MONACO_INPUT_CLASSES: [&str; 2] = ["inputarea", "native-edit-context"];

/// Part of a code editor the focused element is, by its UI Automation name, class name and AutomationId
/// Signs from the VS Code sources (`microsoft/vscode`, main, 2026-11-13):
/// - both the code area and the chat input are Monaco editors, so the class name only says «a Monaco editor»;
/// - the chat input's aria label starts with «Chat Input» (`chatInputPart.ts`, `chatInput.accessibilityHelp`), a code
///   editor's is the file's label (`textEditor.ts`, `computeEditorAriaLabel`);
/// - while VS Code's screen reader mode is off every Monaco element has the same label «The editor is not accessible
///   at this time. …» (`screenReaderUtils.ts`): the part cannot be told, `Unknown`;
/// - Monaco sets no `id`, so the AutomationId says nothing; it is taken so that a sign found later fits here.
///
/// Not found: the labels in other display languages of VS Code (only the English one is recognized, others give
/// `Main`), and whether Cursor and Windsurf keep the chat input of VS Code (they are closed forks with their own AI
/// panes): for them only the Monaco signs above are used.
pub fn editor_area(exe: &str, name: &str, class_name: &str, _automation_id: &str) -> crate::suggest::EditorArea {
    use crate::suggest::EditorArea;
    if classify(exe) != AppClass::CodeEditor || !class_name.split_whitespace().any(|c| MONACO_INPUT_CLASSES.contains(&c)) {
        return EditorArea::Unknown;
    }
    let name = name.trim_start();
    if name.starts_with("Chat Input") {
        EditorArea::Chat
    } else if name.is_empty() || name.starts_with("The editor is not accessible") {
        EditorArea::Unknown
    } else {
        EditorArea::Main
    }
}

/// The key of a per-app or per-site entry the user adds in the settings, from what he typed or picked: an
/// executable (`WINWORD.EXE`, a full path, or a name without a dot such as `code`) is an application by its
/// [`app_key`]; anything else with a dot is a site by [`crate::rules::site_key`] (`https://Mail.Google.com/mail/u/0`
/// → `mail.google.com`). `None` when nothing usable is left.
pub fn rule_key(input: &str) -> Option<RuleKey> {
    let t = input.trim();
    if t.is_empty() {
        return None;
    }
    if t.to_lowercase().ends_with(".exe") || t.contains('\\') || !t.contains('.') {
        let key = app_key(t);
        let key = key.trim();
        return (!key.is_empty()).then(|| RuleKey::App(key.to_string()));
    }
    site_key(t).filter(|h| h.contains('.')).map(RuleKey::Site)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_metadata_covers_exact_classification_and_protected_sources() {
        let all: Vec<_> = builtin_apps().collect();
        assert_eq!(
            all.len(),
            TERMINALS.len() + CODE_EDITORS.len() + PASSWORD_MANAGERS.len() + REMOTE_DESKTOPS.len()
        );
        for item in all {
            assert_eq!(classify(item.exe), item.class);
            assert_eq!(builtin(&format!("C:\\Apps\\{}.EXE", item.exe)), Some(item));
            assert_eq!(
                item.locked,
                matches!(
                    item.class,
                    AppClass::PasswordManager | AppClass::RemoteDesktop
                )
            );
        }
        assert_eq!(builtin("notepad.exe"), None);
    }

    #[test]
    fn rule_key_takes_apps_and_sites() {
        let app = |k: &str| Some(RuleKey::App(k.into()));
        let site = |k: &str| Some(RuleKey::Site(k.into()));
        assert_eq!(rule_key("WINWORD.EXE"), app("winword"));
        assert_eq!(rule_key(r"C:\Program Files\Microsoft VS Code\Code.exe"), app("code"));
        assert_eq!(rule_key("  code "), app("code"));
        assert_eq!(rule_key("Code - Insiders"), app("code - insiders"));
        assert_eq!(rule_key("https://Mail.Google.com/mail/u/0?x=1"), site("mail.google.com"));
        assert_eq!(rule_key("user@docs.google.com:443/"), site("docs.google.com"));
        assert_eq!(rule_key("пример.рф"), site("пример.рф"));
        assert_eq!(rule_key("notion.so."), site("notion.so"));
        assert_eq!(rule_key("www.github.com"), site("github.com"));
        assert_eq!(rule_key(""), None);
        assert_eq!(rule_key("   "), None);
        assert_eq!(rule_key("https://"), None);
        assert_eq!(rule_key("a b.com"), None);
        assert_eq!(rule_key(".exe"), None);
        // The key finds the rule the suggestion logic looks up for that app.
        let mut rules = crate::rules::Rules::default();
        assert!(rules.set(rule_key("Cursor.exe").unwrap(), crate::rules::AppRule { tab_disabled: true, ..Default::default() }));
        assert!(rules.resolve(r"C:\Apps\cursor.EXE", None).tab_disabled);
        assert_eq!(classify("cursor"), AppClass::CodeEditor);
    }

    #[test]
    fn app_key_strips_directory_extension_and_case() {
        assert_eq!(app_key(r"C:\Program Files\Microsoft VS Code\Code.exe"), "code");
        assert_eq!(app_key("notepad.EXE"), "notepad");
        assert_eq!(app_key("/x/Telegram"), "telegram");
        assert_eq!(app_key("WINWORD.exe"), "winword");
    }

    #[test]
    fn classes_of_the_supported_applications() {
        assert_eq!(classify("WindowsTerminal.exe"), AppClass::Terminal);
        assert_eq!(classify("pwsh.exe"), AppClass::Terminal);
        assert_eq!(classify("cmd.exe"), AppClass::Terminal);
        assert_eq!(classify("Code.exe"), AppClass::CodeEditor);
        assert_eq!(classify("Cursor.exe"), AppClass::CodeEditor);
        assert_eq!(classify("Windsurf.exe"), AppClass::CodeEditor);
        assert_eq!(classify("KeePassXC.exe"), AppClass::PasswordManager);
        assert_eq!(classify("1Password.exe"), AppClass::PasswordManager);
        assert_eq!(classify("mstsc.exe"), AppClass::RemoteDesktop);
        assert_eq!(classify("notepad.exe"), AppClass::Normal);
        assert_eq!(classify("chrome.exe"), AppClass::Normal);
        // a name that merely contains a listed one is not that application
        assert_eq!(classify("codex.exe"), AppClass::Normal);
    }

    #[test]
    fn the_part_of_a_code_editor_by_the_signs_of_vs_code() {
        use crate::suggest::EditorArea;
        let chat = "Chat Input (Agent), edit files in your workspace., Claude Sonnet. Press Enter to send out the request.";
        let monaco = "inputarea monaco-mouse-cursor-text";
        assert_eq!(editor_area("Code.exe", chat, monaco, ""), EditorArea::Chat);
        assert_eq!(editor_area("Cursor.exe", "Chat Input (Ask), ask questions or type / for topics.", "native-edit-context", ""), EditorArea::Chat);
        assert_eq!(editor_area("Code.exe", "main.rs, Editor Group 1", monaco, ""), EditorArea::Main);
        assert_eq!(editor_area("code.exe", "main.rs", "native-edit-context", ""), EditorArea::Main);
        let off = "The editor is not accessible at this time. To enable screen reader optimized mode, use Shift+Alt+F1";
        assert_eq!(editor_area("Code.exe", off, monaco, ""), EditorArea::Unknown, "screen reader mode off: both look the same");
        assert_eq!(editor_area("Code.exe", chat, "monaco-list", ""), EditorArea::Unknown, "not the Monaco input");
        assert_eq!(editor_area("Code.exe", chat, "inputareas", ""), EditorArea::Unknown, "a whole class name");
        assert_eq!(editor_area("chrome.exe", chat, monaco, ""), EditorArea::Unknown, "Monaco on a web page is not an editor app");
    }
}
