//! Windows integration. Registry preferences are read from Windows, never inferred from saved JSON.

fn launch_command(exe: &str) -> Result<String, String> {
    if exe.is_empty() || exe.chars().any(|c| matches!(c, '"' | '\0' | '\r' | '\n')) {
        return Err("The executable path cannot be used for launch at login".into());
    }
    // Run invokes the executable directly: shell metacharacters must remain literal. Windows filenames cannot
    // contain quotes; always quoting avoids interpreting the first space as the end of the executable path.
    let command = format!("\"{exe}\"");
    if command.encode_utf16().count() > 260 {
        return Err(
            "The executable path exceeds the Windows Run command limit (260 characters)".into(),
        );
    }
    Ok(command)
}

fn owned_launch_state(value: Option<&str>, expected: &str) -> Result<bool, String> {
    match value {
        None => Ok(false),
        Some(value) if value == expected => Ok(true),
        Some(_) => Err(
            "The WritePilot launch entry belongs to a different executable; it was left unchanged"
                .into(),
        ),
    }
}

/// The executable a launch entry of another copy of WritePilot starts (its command without the quotes); None when the
/// entry is absent or is this copy's. Settings show it as a state of the card, not as an error.
fn foreign_launch_path(value: Option<&str>, expected: &str) -> Option<String> {
    match value {
        Some(value) if value != expected => Some(value.trim().trim_matches('"').to_string()),
        _ => None,
    }
}

/// Whether the entry has to be written (enabled) or deleted: another copy's entry stays as it is unless the user asked,
/// by the card's button, to point it at this copy (`replace_other` with `enabled`). Without that
/// the foreign entry is an error, as before; it is never deleted.
fn launch_change_needed(value: Option<&str>, expected: &str, enabled: bool, replace_other: bool) -> Result<bool, String> {
    match owned_launch_state(value, expected) {
        Ok(owned) => Ok(owned != enabled),
        Err(_) if enabled && replace_other => Ok(true),
        Err(e) => Err(e),
    }
}

fn verify_launch_state(actual: Result<bool, String>, enabled: bool) -> Result<bool, String> {
    let actual = actual?;
    if actual != enabled {
        return Err("Windows did not retain the requested launch at login setting".into());
    }
    Ok(actual)
}

#[cfg(windows)]
pub use native::*;

#[cfg(windows)]
mod native {
    use super::{foreign_launch_path, launch_change_needed, launch_command, owned_launch_state, verify_launch_state};
    use std::path::Path;
    use crate::host::App;
    use windows::{
        Win32::{
            Foundation::ERROR_FILE_NOT_FOUND,
            System::Registry::{
                HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW,
                RegSetKeyValueW,
            },
            UI::{
                Shell::{SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW},
                WindowsAndMessaging::SW_SHOWNORMAL,
            },
        },
        core::{HSTRING, PCWSTR, w},
    };

    const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
    const RUN_VALUE: PCWSTR = w!("WritePilot");
    pub const TRAY_ID: &str = "main";

    #[derive(serde::Serialize)]
    #[cfg_attr(test, derive(serde::Deserialize))]
    pub struct SystemStatus {
        pub launch_at_login: Option<bool>,
        pub launch_at_login_error: Option<String>,
        /// The executable of another copy's launch entry, left unchanged (then no error and no state of this copy).
        pub launch_at_login_other: Option<String>,
        pub windows_suggestions: Option<bool>,
        pub windows_suggestions_error: Option<String>,
    }

    pub fn status() -> SystemStatus {
        let launch = launch_at_login();
        let other = match (read_launch_value(), current_launch_command()) {
            (Ok(value), Ok(expected)) => foreign_launch_path(value.as_deref(), &expected),
            _ => None,
        };
        let typing = crate::env::windows_suggestions_on();
        SystemStatus {
            launch_at_login: launch.as_ref().ok().copied(),
            launch_at_login_error: if other.is_some() { None } else { launch.err() },
            launch_at_login_other: other,
            windows_suggestions: typing.as_ref().ok().copied(),
            windows_suggestions_error: typing.err(),
        }
    }

    fn current_launch_command() -> Result<String, String> {
        let exe =
            std::env::current_exe().map_err(|e| format!("Cannot find the executable: {e}"))?;
        launch_command(
            exe.to_str()
                .ok_or("The executable path is not valid Unicode")?,
        )
    }

    fn read_launch_value() -> Result<Option<String>, String> {
        // A bounded REG_SZ read. Unexpected types, invalid UTF-16 and overlong values are errors, never "off".
        let mut buffer = [0u16; 32768];
        let mut bytes = std::mem::size_of_val(&buffer) as u32;
        // SAFETY: buffer is writable for exactly `bytes`, lives through the call, and only REG_SZ is accepted.
        let result = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                RUN_VALUE,
                RRF_RT_REG_SZ,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        if result == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        result
            .ok()
            .map_err(|e| format!("Cannot read launch at login: {e}"))?;
        let count = bytes as usize / 2;
        if bytes % 2 != 0
            || count == 0
            || count > buffer.len()
            || buffer[count - 1] != 0
            || buffer[..count - 1].contains(&0)
        {
            return Err("Windows returned an invalid launch at login value".into());
        }
        String::from_utf16(&buffer[..count - 1])
            .map(Some)
            .map_err(|_| "The launch at login value is not valid Unicode".into())
    }

    pub fn launch_at_login() -> Result<bool, String> {
        owned_launch_state(read_launch_value()?.as_deref(), &current_launch_command()?)
    }

    pub fn set_launch_at_login(enabled: bool, replace_other: bool) -> Result<bool, String> {
        let command = current_launch_command()?;
        if launch_change_needed(read_launch_value()?.as_deref(), &command, enabled, replace_other)? {
            if enabled {
                let data: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
                // SAFETY: the UTF-16 string and terminating NUL remain alive, and their exact byte size is supplied.
                unsafe {
                    RegSetKeyValueW(
                        HKEY_CURRENT_USER,
                        RUN_KEY,
                        RUN_VALUE,
                        REG_SZ.0,
                        Some(data.as_ptr().cast()),
                        std::mem::size_of_val(data.as_slice()) as u32,
                    )
                }
                .ok()
                .map_err(|e| format!("Cannot enable launch at login: {e}"))?;
            } else {
                // SAFETY: only this application's named value is deleted, never the Run key or other entries.
                let result = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE) };
                if result != ERROR_FILE_NOT_FOUND {
                    result
                        .ok()
                        .map_err(|e| format!("Cannot disable launch at login: {e}"))?;
                }
            }
        }
        verify_launch_state(launch_at_login(), enabled)
    }

    pub fn set_status_item_visible(app: &App, visible: bool) -> Result<(), String> {
        app.on_tray(move |t| t.icon.set_visible(visible).map_err(|e| e.to_string()))
            .ok_or("The WritePilot status item is not available")?
            .map_err(|e| format!("Cannot change status item visibility: {e}"))
    }

    pub fn open_model_folder(path: &Path) -> Result<(), String> {
        // This is the real runtime model directory supplied by the caller, including before the first download.
        std::fs::create_dir_all(path)
            .map_err(|e| format!("Cannot create the model folder: {e}"))?;
        open_target(&HSTRING::from(path.as_os_str()))
    }

    pub fn open_typing_settings() -> Result<(), String> {
        open_target(&HSTRING::from("ms-settings:typing"))
    }

    fn open_target(target: &HSTRING) -> Result<(), String> {
        shell_open(target).map_err(|e| format!("Windows could not open the requested location ({e})"))
    }

    /// Opens a folder, file or URI as Explorer would. The commands run on a short-lived pipe thread:
    /// `SEE_MASK_NOASYNC` makes the call finish its work before it returns, so the thread's end does not cut it off.
    pub fn shell_open(target: &HSTRING) -> windows::core::Result<()> {
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            // no error box of the shell: the error goes back to the window, as ShellExecuteW returned it
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: w!("open"),
            lpFile: PCWSTR(target.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        // SAFETY: the structure and the strings it points to live until the call returns; a path, URL or fixed Settings
        // URI is passed as the target without shell commands or parameters.
        unsafe { ShellExecuteExW(&mut info) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn shell_open_reports_a_missing_target_instead_of_opening_anything() {
        let missing = windows::core::HSTRING::from(r"C:\WritePilot-test-missing\no-such-file.xyz");
        assert!(shell_open(&missing).is_err());
    }

    #[test]
    fn quoted_executable_preserves_spaces_unicode_and_shell_metacharacters() {
        assert_eq!(
            launch_command(r"C:\Программы\WritePilot & (local) %1\writepilot.exe").unwrap(),
            "\"C:\\Программы\\WritePilot & (local) %1\\writepilot.exe\""
        );
    }

    #[test]
    fn invalid_or_unlaunchable_run_commands_are_rejected() {
        for path in [
            "",
            "C:\\bad\"name.exe",
            "C:\\bad\0name.exe",
            "C:\\bad\nname.exe",
        ] {
            assert!(launch_command(path).is_err(), "{path:?}");
        }
        assert!(launch_command(&format!("C:\\{}.exe", "a".repeat(260))).is_err());
    }

    #[test]
    fn another_copys_entry_is_named_by_its_executable() {
        let expected = r#""C:\WritePilot\writepilot.exe""#;
        assert_eq!(foreign_launch_path(None, expected), None);
        assert_eq!(foreign_launch_path(Some(expected), expected), None);
        assert_eq!(
            foreign_launch_path(Some(r#""C:\Apps\WritePilot\writepilot.exe""#), expected).as_deref(),
            Some(r"C:\Apps\WritePilot\writepilot.exe")
        );
    }

    #[test]
    fn another_copys_entry_is_replaced_only_when_asked() {
        let expected = r#""C:\WritePilot\writepilot.exe""#;
        let other = Some(r#""C:\Apps\WritePilot\writepilot.exe""#);
        assert!(launch_change_needed(other, expected, true, false).is_err());
        assert!(launch_change_needed(other, expected, false, false).is_err());
        assert!(launch_change_needed(other, expected, false, true).is_err(), "never deletes another copy's entry");
        assert_eq!(launch_change_needed(other, expected, true, true), Ok(true));
        assert_eq!(launch_change_needed(None, expected, true, true), Ok(true));
        assert_eq!(launch_change_needed(Some(expected), expected, true, true), Ok(false));
        assert_eq!(launch_change_needed(Some(expected), expected, false, false), Ok(true));
        assert_eq!(launch_change_needed(None, expected, false, false), Ok(false));
    }

    #[test]
    fn only_exact_current_executable_entry_is_owned() {
        let expected = r#""C:\WritePilot\writepilot.exe""#;
        assert_eq!(owned_launch_state(None, expected).unwrap(), false);
        assert_eq!(owned_launch_state(Some(expected), expected).unwrap(), true);
        assert!(owned_launch_state(Some(r#""C:\Other\writepilot.exe""#), expected).is_err());
        assert!(
            owned_launch_state(
                Some(r#""C:\WritePilot\writepilot.exe" --unexpected"#),
                expected
            )
            .is_err()
        );
    }

    #[test]
    fn write_success_requires_matching_readback_and_propagates_read_error() {
        assert_eq!(verify_launch_state(Ok(true), true).unwrap(), true);
        assert_eq!(verify_launch_state(Ok(false), false).unwrap(), false);
        assert!(verify_launch_state(Ok(false), true).is_err());
        assert!(verify_launch_state(Ok(true), false).is_err());
        assert_eq!(
            verify_launch_state(Err("access denied".into()), false),
            Err("access denied".into())
        );
    }
}
