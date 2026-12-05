//! The font of editors and terminals whose fields name none, from their own settings: VS Code
//! and its forks (Cursor, VSCodium) and Windows Terminal. Only the family list and the size are taken from the files;
//! nothing else of them is kept or logged.

use serde_json::Value;

/// A font from an application's settings: families in order of preference (the first installed one is drawn) and the
/// size as the file gives it (VS Code: CSS pixels at zoom 100 %; Windows Terminal: points).
#[derive(Debug, Clone, PartialEq)]
pub struct EditorFont {
    pub families: Vec<String>,
    pub size: Option<f32>,
}

/// JSON with comments (`//`, `/* */`) and trailing commas, as VS Code and Windows Terminal write their settings, read
/// as JSON: comments and commas before `}` or `]` are dropped outside strings.
pub fn parse_jsonc(text: &str) -> Option<Value> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => {
                    if let Some(n) = chars.next() {
                        out.push(n);
                    }
                }
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            _ => out.push(c),
        }
    }
    // trailing commas: a comma followed only by whitespace up to `}` or `]`
    let bytes: Vec<char> = out.chars().collect();
    let mut cleaned = String::with_capacity(out.len());
    let mut in_string = false;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if in_string {
            cleaned.push(c);
            if c == '\\' && i + 1 < bytes.len() {
                cleaned.push(bytes[i + 1]);
                i += 2;
                continue;
            }
            if c == '"' {
                in_string = false;
            }
        } else if c == '"' {
            in_string = true;
            cleaned.push(c);
        } else if c == ',' {
            let next = bytes[i + 1..].iter().find(|n| !n.is_whitespace());
            if !matches!(next, Some('}') | Some(']')) {
                cleaned.push(c);
            }
        } else {
            cleaned.push(c);
        }
        i += 1;
    }
    serde_json::from_str(&cleaned).ok()
}

/// A CSS-like family list («'Fira Code', Consolas, 'Courier New', monospace») as names: quotes dropped, generic
/// families (`monospace`, `serif`, `sans-serif`) left out.
pub fn family_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(|f| f.trim().trim_matches(|c| c == '\'' || c == '"').trim().to_owned())
        .filter(|f| !f.is_empty() && !["monospace", "serif", "sans-serif", "system-ui"].contains(&f.to_ascii_lowercase().as_str()))
        .collect()
}

/// VS Code's own default editor font on Windows.
const VSCODE_DEFAULT: &str = "Consolas, 'Courier New', monospace";

/// `editor.fontFamily` and `editor.fontSize` of a VS Code `settings.json`; VS Code's defaults when they are not set
/// (Consolas, 14 px).
pub fn vscode_font(settings: &Value) -> EditorFont {
    let family = settings.get("editor.fontFamily").and_then(Value::as_str).unwrap_or(VSCODE_DEFAULT);
    let families = family_list(family);
    let size = settings.get("editor.fontSize").and_then(Value::as_f64).map(|s| s as f32).or(Some(14.0));
    EditorFont { families: if families.is_empty() { family_list(VSCODE_DEFAULT) } else { families }, size }
}

/// The font of Windows Terminal's default profile in its `settings.json`: the profile's own `font.face`/`font.size`
/// (or the older `fontFace`/`fontSize`) over `profiles.defaults`, Terminal's default Cascadia Mono 12 under both.
pub fn terminal_font(settings: &Value) -> EditorFont {
    let face_of = |p: &Value| {
        p.get("font").and_then(|f| f.get("face")).and_then(Value::as_str).or_else(|| p.get("fontFace").and_then(Value::as_str)).map(str::to_owned)
    };
    let size_of = |p: &Value| p.get("font").and_then(|f| f.get("size")).and_then(Value::as_f64).or_else(|| p.get("fontSize").and_then(Value::as_f64));
    let profiles = settings.get("profiles");
    let defaults = profiles.and_then(|p| p.get("defaults"));
    let list = profiles.and_then(|p| p.get("list").or(Some(p))).and_then(Value::as_array);
    let default_guid = settings.get("defaultProfile").and_then(Value::as_str);
    let profile = list.and_then(|l| l.iter().find(|p| p.get("guid").and_then(Value::as_str).is_some_and(|g| Some(g) == default_guid)));
    let face = profile.and_then(face_of).or_else(|| defaults.and_then(face_of)).unwrap_or_else(|| "Cascadia Mono".into());
    let size = profile.and_then(size_of).or_else(|| defaults.and_then(size_of)).unwrap_or(12.0);
    EditorFont { families: family_list(&face), size: Some(size as f32) }
}

/// Which settings file an application (its `.exe` name, lower case) keeps its font in, and how to read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    VsCode(&'static str),
    Terminal,
}

/// The applications whose settings are read: VS Code and forks by their folder under `%APPDATA%`.
pub fn kind_of(app: &str) -> Option<Kind> {
    match app.to_ascii_lowercase().as_str() {
        "code.exe" => Some(Kind::VsCode("Code")),
        "code - insiders.exe" => Some(Kind::VsCode("Code - Insiders")),
        "cursor.exe" => Some(Kind::VsCode("Cursor")),
        "vscodium.exe" | "codium.exe" => Some(Kind::VsCode("VSCodium")),
        "windowsterminal.exe" => Some(Kind::Terminal),
        _ => None,
    }
}

/// The settings files to try, in order: for VS Code the portable `data\user-data\User\settings.json` next to the
/// executable (when its path is known), then `%APPDATA%\<folder>\User\settings.json`; for Windows Terminal the store
/// package's and the preview's `LocalState\settings.json`, then the unpackaged one.
pub fn settings_paths(kind: Kind, exe_dir: Option<&std::path::Path>, appdata: Option<&std::path::Path>, local: Option<&std::path::Path>) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    match kind {
        Kind::VsCode(folder) => {
            if let Some(d) = exe_dir {
                out.push(d.join("data").join("user-data").join("User").join("settings.json"));
            }
            if let Some(a) = appdata {
                out.push(a.join(folder).join("User").join("settings.json"));
            }
        }
        Kind::Terminal => {
            if let Some(l) = local {
                for package in ["Microsoft.WindowsTerminal_8wekyb3d8bbwe", "Microsoft.WindowsTerminalPreview_8wekyb3d8bbwe"] {
                    out.push(l.join("Packages").join(package).join("LocalState").join("settings.json"));
                }
                out.push(l.join("Microsoft").join("Windows Terminal").join("settings.json"));
            }
        }
    }
    out
}

/// The font from the first settings file that exists; the application's default font when none does.
pub fn read(kind: Kind, paths: &[std::path::PathBuf]) -> EditorFont {
    let parsed = paths.iter().find_map(|p| std::fs::read_to_string(p).ok()).and_then(|t| parse_jsonc(&t)).unwrap_or(Value::Null);
    match kind {
        Kind::VsCode(_) => vscode_font(&parsed),
        Kind::Terminal => terminal_font(&parsed),
    }
}

/// The last modification of the first existing file of `paths`: the font is read again only when it changed.
pub fn stamp(paths: &[std::path::PathBuf]) -> Option<(std::path::PathBuf, std::time::SystemTime)> {
    paths.iter().find_map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok().map(|t| (p.clone(), t)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vscode_settings_with_comments_and_trailing_commas() {
        let text = r#"{
            // the editor
            "editor.fontFamily": "'Fira Code', Consolas, 'Courier New', monospace", /* the list */
            "editor.fontSize": 15,
            "workbench.colorTheme": "Default Dark+",
            "files.exclude": { "**/.git": true, },
            "url": "https://example.com/a//b", // a // inside a string stays
        }"#;
        let v = parse_jsonc(text).expect("reads");
        assert_eq!(v["url"], "https://example.com/a//b");
        let f = vscode_font(&v);
        assert_eq!(f.families, vec!["Fira Code", "Consolas", "Courier New"]);
        assert_eq!(f.size, Some(15.0));
    }

    #[test]
    fn vscode_without_a_font_setting_has_its_default() {
        let f = vscode_font(&parse_jsonc("{ \"editor.tabSize\": 2 }").unwrap());
        assert_eq!(f.families, vec!["Consolas", "Courier New"]);
        assert_eq!(f.size, Some(14.0));
        assert_eq!(vscode_font(&Value::Null).families, vec!["Consolas", "Courier New"], "no file at all");
    }

    #[test]
    fn terminal_default_profile_over_defaults_over_cascadia() {
        let text = r#"{
            "defaultProfile": "{574e775e-4f2a-5b96-ac1e-a2962a402336}",
            "profiles": {
                "defaults": { "font": { "face": "Cascadia Code", "size": 11 } },
                "list": [
                    { "guid": "{0caa0dad-35be-5f56-a8ff-afceeeaa6101}", "name": "cmd", "font": { "face": "Consolas" } },
                    { "guid": "{574e775e-4f2a-5b96-ac1e-a2962a402336}", "name": "PowerShell", "fontFace": "JetBrains Mono", },
                ],
            },
        }"#;
        let f = terminal_font(&parse_jsonc(text).unwrap());
        assert_eq!(f.families, vec!["JetBrains Mono"]);
        assert_eq!(f.size, Some(11.0), "the profile names no size: the defaults' one");
        let f = terminal_font(&parse_jsonc(r#"{ "profiles": { "list": [] } }"#).unwrap());
        assert_eq!((f.families, f.size), (vec!["Cascadia Mono".to_owned()], Some(12.0)));
    }

    #[test]
    fn which_applications_and_files() {
        assert_eq!(kind_of("Code.exe"), Some(Kind::VsCode("Code")));
        assert_eq!(kind_of("WindowsTerminal.exe"), Some(Kind::Terminal));
        assert_eq!(kind_of("notepad.exe"), None);
        let p = settings_paths(Kind::VsCode("Cursor"), Some(std::path::Path::new("D:/apps/cursor")), Some(std::path::Path::new("C:/u/AppData/Roaming")), None);
        assert_eq!(p.len(), 2);
        assert!(p[0].ends_with("data/user-data/User/settings.json"));
        assert!(p[1].ends_with("Cursor/User/settings.json"));
    }
}
