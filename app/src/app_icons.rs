//! App icons are local executable resources, resolved from process image metadata,
//! then the registered App Paths and Windows search path. No process memory or network lookup.

#[cfg(windows)]
#[derive(serde::Serialize)]
#[cfg_attr(test, derive(serde::Deserialize))]
pub struct IconPixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Only a process basename is accepted from the WebView; callers cannot select arbitrary files.
fn executable_name(input: &str) -> Option<String> {
    let name = input.trim();
    if name.is_empty()
        || name.len() > 255
        || name.contains(['/', '\\', ':', '\0', '"', '*', '?', '<', '>', '|'])
        || name == "."
        || name == ".."
        || name.ends_with([' ', '.'])
    {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    let stem = lower.split('.').next().unwrap_or("");
    let numbered_device = stem
        .strip_prefix("com")
        .or_else(|| stem.strip_prefix("lpt"))
        .is_some_and(|number| {
            matches!(
                number,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        });
    if numbered_device
        || matches!(
            stem,
            "con" | "prn" | "aux" | "nul" | "clock$" | "conin$" | "conout$"
        )
    {
        return None;
    }
    let exe = if lower.ends_with(".exe") {
        name.to_string()
    } else {
        format!("{name}.exe")
    };
    (exe.len() > 4).then_some(exe)
}

/// Reject UNC/device paths, traversal, alternate streams and closed/private directories.
fn local_image_path(path: &str, exe: &str) -> bool {
    let b = path.as_bytes();
    if b.len() < 4
        || !b[0].is_ascii_alphabetic()
        || b[1] != b':'
        || !matches!(b[2], b'\\' | b'/')
        || path[2..].contains([':', '\0'])
    {
        return false;
    }
    let parts: Vec<_> = path.split(['\\', '/']).collect();
    !parts.iter().any(|p| {
        p.ends_with([' ', '.'])
            || matches!(
                p.to_ascii_lowercase().as_str(),
                "." | ".." | "private" | ".secrets" | "secrets" | "credentials"
            )
    }) && parts.last().is_some_and(|p| p.eq_ignore_ascii_case(exe))
}

/// Reconstruct straight RGBA from draws over black and white. This also preserves
/// transparency of legacy masked icons whose bitmap has no alpha channel.
fn rgba_from_backgrounds(black: &[u8], white: &[u8]) -> Vec<u8> {
    black
        .chunks_exact(4)
        .zip(white.chunks_exact(4))
        .flat_map(|(b, w)| {
            let transmission = (0..3)
                .map(|i| w[i].saturating_sub(b[i]))
                .max()
                .unwrap_or(255);
            let alpha = 255 - transmission;
            let straight = |channel: u8| {
                if alpha == 0 {
                    0
                } else {
                    ((channel as u32 * 255 + alpha as u32 / 2) / alpha as u32).min(255) as u8
                }
            };
            [straight(b[2]), straight(b[1]), straight(b[0]), alpha]
        })
        .collect()
}

#[cfg(windows)]
pub fn get_icon(exe: &str) -> Result<Option<IconPixels>, String> {
    native::get_icon(exe)
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::{mem::size_of, ptr::null_mut};
    use windows::{
        Win32::{
            Foundation::{CloseHandle, HANDLE},
            Graphics::Gdi::{
                BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
                DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, HBITMAP, HDC, HGDIOBJ,
                SelectObject,
            },
            Storage::FileSystem::{
                FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW, GetFileAttributesW,
                INVALID_FILE_ATTRIBUTES, SearchPathW,
            },
            System::{
                Diagnostics::ToolHelp::{
                    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                    TH32CS_SNAPPROCESS,
                },
                Registry::{
                    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_EXPAND_SZ,
                    RRF_RT_REG_SZ, RRF_SUBKEY_WOW6432KEY, RRF_SUBKEY_WOW6464KEY, RegGetValueW,
                },
                Threading::{
                    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                    QueryFullProcessImageNameW,
                },
            },
            UI::{
                Shell::ExtractIconExW,
                WindowsAndMessaging::{
                    DI_NORMAL, DestroyIcon, DrawIconEx, GetSystemMetrics, HICON, SM_CXSMICON,
                    SM_CYSMICON,
                },
            },
        },
        core::{PCWSTR, PWSTR},
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }
    fn from_wide(s: &[u16]) -> String {
        String::from_utf16_lossy(&s[..s.iter().position(|c| *c == 0).unwrap_or(s.len())])
    }

    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
    struct OwnedIcon(HICON);
    impl Drop for OwnedIcon {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyIcon(self.0);
            }
        }
    }

    fn running_images(exe: &str) -> Vec<String> {
        let mut paths = Vec::new();
        unsafe {
            let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
                return paths;
            };
            let snapshot = OwnedHandle(snapshot);
            let mut entry = PROCESSENTRY32W {
                dwSize: size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut found = Process32FirstW(snapshot.0, &mut entry).is_ok();
            while found {
                if from_wide(&entry.szExeFile).eq_ignore_ascii_case(exe) {
                    if let Ok(process) = OpenProcess(
                        PROCESS_QUERY_LIMITED_INFORMATION,
                        false,
                        entry.th32ProcessID,
                    ) {
                        let process = OwnedHandle(process);
                        let mut buffer = vec![0u16; 32768];
                        let mut len = buffer.len() as u32;
                        if QueryFullProcessImageNameW(
                            process.0,
                            PROCESS_NAME_WIN32,
                            PWSTR(buffer.as_mut_ptr()),
                            &mut len,
                        )
                        .is_ok()
                        {
                            let path = String::from_utf16_lossy(&buffer[..len as usize]);
                            if local_image_path(&path, exe) && !paths.contains(&path) {
                                paths.push(path);
                            }
                        }
                    }
                }
                found = Process32NextW(snapshot.0, &mut entry).is_ok();
            }
        }
        paths
    }

    fn registered_image(
        root: HKEY,
        exe: &str,
        view: windows::Win32::System::Registry::REG_ROUTINE_FLAGS,
    ) -> Option<String> {
        let key = wide(&format!(
            "Software\\Microsoft\\Windows\\CurrentVersion\\App Paths\\{exe}"
        ));
        let mut buffer = vec![0u16; 32768];
        let mut bytes = (buffer.len() * 2) as u32;
        let status = unsafe {
            RegGetValueW(
                root,
                PCWSTR(key.as_ptr()),
                PCWSTR::null(),
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | view,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        if status.is_err() {
            return None;
        }
        let path = from_wide(&buffer).trim().trim_matches('"').to_string();
        local_image_path(&path, exe).then_some(path)
    }

    /// Fixed local drives only; inspect each ancestor before following any reparse point.
    fn local_directory(path: &str) -> bool {
        let path = path.trim_end_matches(['\\', '/']);
        let bytes = path.as_bytes();
        if bytes.len() < 2
            || !bytes[0].is_ascii_alphabetic()
            || bytes[1] != b':'
            || (bytes.len() > 2 && !matches!(bytes[2], b'\\' | b'/'))
            || path[2..].contains([':', '\0'])
        {
            return false;
        }
        let root = wide(&format!("{}\\", &path[..2]));
        // DRIVE_FIXED = 3. Mapped network drives are rejected before filesystem access.
        if unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) } != 3 {
            return false;
        }
        let mut current = path[..2].to_string();
        for component in path[2..].split(['\\', '/']).filter(|p| !p.is_empty()) {
            if component.ends_with([' ', '.'])
                || matches!(
                    component.to_ascii_lowercase().as_str(),
                    "." | ".." | "private" | ".secrets" | "secrets" | "credentials"
                )
            {
                return false;
            }
            current.push('\\');
            current.push_str(component);
            let name = wide(&current);
            let attributes = unsafe { GetFileAttributesW(PCWSTR(name.as_ptr())) };
            if attributes == INVALID_FILE_ATTRIBUTES
                || attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            {
                return false;
            }
        }
        true
    }

    fn search_image(exe: &str) -> Option<String> {
        // Supply an explicit local-only path, since the default SearchPath may follow UNC PATH entries.
        let mut directories = Vec::new();
        if let Ok(current) = std::env::current_exe() {
            if let Some(parent) = current.parent() {
                directories.push(parent.to_string_lossy().into_owned());
            }
        }
        if let Some(root) = std::env::var_os("SystemRoot") {
            let root = root.to_string_lossy();
            directories.push(format!("{root}\\System32"));
            directories.push(root.into_owned());
        }
        if let Some(path) = std::env::var_os("PATH") {
            directories
                .extend(std::env::split_paths(&path).map(|p| p.to_string_lossy().into_owned()));
        }
        directories.retain(|path| local_directory(path));
        if directories.is_empty() {
            return None;
        }
        let paths = wide(&directories.join(";"));
        let name = wide(exe);
        let mut buffer = vec![0u16; 32768];
        let count = unsafe {
            SearchPathW(
                PCWSTR(paths.as_ptr()),
                PCWSTR(name.as_ptr()),
                PCWSTR::null(),
                Some(&mut buffer),
                None,
            )
        };
        if count == 0 || count as usize >= buffer.len() {
            return None;
        }
        let path = String::from_utf16_lossy(&buffer[..count as usize]);
        local_image_path(&path, exe).then_some(path)
    }

    struct Surface {
        dc: HDC,
        bitmap: HBITMAP,
        previous: HGDIOBJ,
        bits: *mut u8,
        len: usize,
    }
    impl Drop for Surface {
        fn drop(&mut self) {
            unsafe {
                let _ = SelectObject(self.dc, self.previous);
                let _ = DeleteObject(self.bitmap.into());
                let _ = DeleteDC(self.dc);
            }
        }
    }
    impl Surface {
        fn new(width: i32, height: i32) -> Result<Self, String> {
            unsafe {
                let dc = CreateCompatibleDC(None);
                if dc.is_invalid() {
                    return Err("CreateCompatibleDC failed".into());
                }
                let info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: width,
                        biHeight: -height,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits = null_mut();
                let bitmap =
                    match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                        Ok(bitmap) => bitmap,
                        Err(e) => {
                            let _ = DeleteDC(dc);
                            return Err(e.to_string());
                        }
                    };
                let previous = SelectObject(dc, bitmap.into());
                if bits.is_null() || previous.is_invalid() {
                    if !previous.is_invalid() {
                        let _ = SelectObject(dc, previous);
                    }
                    let _ = DeleteObject(bitmap.into());
                    let _ = DeleteDC(dc);
                    return Err("SelectObject failed".into());
                }
                Ok(Self {
                    dc,
                    bitmap,
                    previous,
                    bits: bits.cast(),
                    len: width as usize * height as usize * 4,
                })
            }
        }
        fn draw(
            &mut self,
            icon: HICON,
            width: i32,
            height: i32,
            background: u8,
        ) -> Result<Vec<u8>, String> {
            unsafe {
                std::ptr::write_bytes(self.bits, background, self.len);
                DrawIconEx(self.dc, 0, 0, icon, width, height, 0, None, DI_NORMAL)
                    .map_err(|e| e.to_string())?;
                GdiFlush().ok().map_err(|e| e.to_string())?;
                Ok(std::slice::from_raw_parts(self.bits, self.len).to_vec())
            }
        }
    }

    fn extract(path: &str) -> Result<Option<IconPixels>, String> {
        unsafe {
            let path = wide(path);
            let mut icon = HICON::default();
            let count = ExtractIconExW(PCWSTR(path.as_ptr()), 0, None, Some(&mut icon), 1);
            if icon.is_invalid() {
                return Ok(None);
            }
            let icon = OwnedIcon(icon);
            if count == 0 || count == u32::MAX {
                return Ok(None);
            }
            let width = GetSystemMetrics(SM_CXSMICON).clamp(16, 64);
            let height = GetSystemMetrics(SM_CYSMICON).clamp(16, 64);
            let mut surface = Surface::new(width, height)?;
            let black = surface.draw(icon.0, width, height, 0)?;
            let white = surface.draw(icon.0, width, height, 255)?;
            Ok(Some(IconPixels {
                width: width as u32,
                height: height as u32,
                rgba: rgba_from_backgrounds(&black, &white),
            }))
        }
    }

    pub(super) fn get_icon(input: &str) -> Result<Option<IconPixels>, String> {
        let Some(exe) = executable_name(input) else {
            return Ok(None);
        };
        let mut paths = running_images(&exe);
        for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
            for view in [RRF_SUBKEY_WOW6464KEY, RRF_SUBKEY_WOW6432KEY] {
                if let Some(path) = registered_image(root, &exe, view) {
                    if !paths.contains(&path) {
                        paths.push(path);
                    }
                }
            }
        }
        if let Some(path) = search_image(&exe) {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        for path in paths {
            // Check the full resource path, including its file, without following junctions.
            if !local_directory(&path) {
                continue;
            }
            if let Some(icon) = extract(&path)? {
                return Ok(Some(icon));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_cannot_select_arbitrary_paths_or_streams() {
        assert_eq!(
            executable_name("Code - Insiders"),
            Some("Code - Insiders.exe".into())
        );
        assert_eq!(executable_name("Telegram.EXE"), Some("Telegram.EXE".into()));
        for bad in [
            "",
            ".exe",
            "..",
            "C:\\Windows\\notepad.exe",
            "\\\\server\\app.exe",
            "x:stream",
            "a\0b",
            "*.exe",
            "a.exe.",
            "CON",
            "nul.exe",
            "LPT1.exe",
            "COM9.exe",
        ] {
            assert_eq!(executable_name(bad), None, "{bad:?}");
        }
    }
    #[test]
    fn only_local_matching_executables_are_read() {
        assert!(local_image_path(
            "C:\\Program Files\\Code\\Code.exe",
            "code.exe"
        ));
        for bad in [
            "\\\\server\\Code.exe",
            "\\\\?\\C:\\Code.exe",
            "C:Code.exe",
            "C:\\private\\Code.exe",
            "C:\\.secrets\\Code.exe",
            "C:\\apps\\..\\Code.exe",
            "C:\\apps\\Code.exe:stream",
            "C:\\apps\\Other.exe",
            "C:\\private.\\Code.exe",
            "C:\\apps\\.. \\Code.exe",
        ] {
            assert!(!local_image_path(bad, "code.exe"), "{bad}");
        }
    }
    #[test]
    fn drawing_backgrounds_preserves_mask_and_unpremultiplies_alpha() {
        let black = [0, 0, 0, 0, 0, 0, 255, 0, 0, 64, 128, 128];
        let white = [255, 255, 255, 0, 0, 0, 255, 0, 127, 191, 255, 255];
        assert_eq!(
            rgba_from_backgrounds(&black, &white),
            [0, 0, 0, 0, 255, 0, 0, 255, 255, 128, 0, 128]
        );
    }
}
