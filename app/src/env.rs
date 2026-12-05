//! What the application asks Windows: the language, the time zone and the typing settings.

use windows::Win32::Globalization::{GetUserDefaultLocaleName, GetUserDefaultUILanguage, LCIDToLocaleName};
use writepilot_core::settings::Language;
use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_DWORD, RRF_RT_REG_DWORD, RegGetValueW, RegSetKeyValueW};
use windows::core::w;

/// The interface language «As in Windows» means: the user interface language of Windows as a tag (`zh-CN`, `ru-RU`)
/// through [`Language::of_windows`].
pub fn system_language() -> Language {
    // SAFETY: no arguments, returns a language id.
    let lang = unsafe { GetUserDefaultUILanguage() };
    let mut buf = [0u16; 85]; // LOCALE_NAME_MAX_LENGTH
    // SAFETY: the buffer is local and its length is passed with it.
    let n = unsafe { LCIDToLocaleName(u32::from(lang), Some(&mut buf), 0) };
    Language::of_windows(&String::from_utf16_lossy(&buf[..(n.max(1) as usize - 1)]))
}

/// The user's locale as a BCP 47 tag (`ru-RU`, `en-US`), for the default «Custom AI Instructions»
/// («based on your language and region»); empty when Windows does not say.
pub fn locale_tag() -> String {
    // LOCALE_NAME_MAX_LENGTH
    let mut buf = [0u16; 85];
    // SAFETY: the buffer is local and its length is passed with it.
    let n = unsafe { GetUserDefaultLocaleName(&mut buf) };
    if n <= 1 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize - 1])
}

/// Minutes the local time is ahead of UTC now (Dubai +240), daylight saving included; 0 when Windows does not say.
pub fn utc_offset_min() -> i32 {
    let mut tz = TIME_ZONE_INFORMATION::default();
    // SAFETY: a structure filled in place.
    let id = unsafe { GetTimeZoneInformation(&mut tz) };
    // TIME_ZONE_ID_STANDARD 1, TIME_ZONE_ID_DAYLIGHT 2; the bias is UTC minus local time.
    match id {
        1 => -(tz.Bias + tz.StandardBias),
        2 => -(tz.Bias + tz.DaylightBias),
        0 => -tz.Bias,
        _ => 0,
    }
}

/// Where Windows keeps "Show text suggestions when typing on the physical keyboard" (Settings > Time & language >
/// Typing): DWORD `EnableHwkbTextPrediction`, 1 on, 0 off; without the value the setting is off, which is the default
/// of Windows. Source: the REG files of the ElevenForum tutorial "Enable or Disable Text Suggestions in Windows 11".
const INPUT_SETTINGS: windows::core::PCWSTR = w!(r"Software\Microsoft\Input\Settings");
const HWKB_PREDICTION: windows::core::PCWSTR = w!("EnableHwkbTextPrediction");

/// Whether the own text suggestions of Windows for the physical keyboard are on (the wizard offers to turn
/// them off so the two suggestions do not fight over the same place). `Err` when the value cannot be read.
pub fn windows_suggestions_on() -> Result<bool, String> {
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: a DWORD read into a local of the given size.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            INPUT_SETTINGS,
            HWKB_PREDICTION,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut core::ffi::c_void),
            Some(&mut size),
        )
    };
    if r == ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    r.ok().map_err(|e| format!("cannot read EnableHwkbTextPrediction: {e}"))?;
    Ok(value != 0)
}

/// Turns the own text suggestions of Windows for the physical keyboard off: writes 0 into the one value above.
pub fn turn_off_windows_suggestions() -> Result<(), String> {
    let value = 0u32;
    // SAFETY: the data pointer and its size describe the local DWORD, alive during the call.
    let r = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            INPUT_SETTINGS,
            HWKB_PREDICTION,
            REG_DWORD.0,
            Some(&value as *const u32 as *const core::ffi::c_void),
            std::mem::size_of::<u32>() as u32,
        )
    };
    r.ok().map_err(|e| format!("cannot write EnableHwkbTextPrediction: {e}"))
}
