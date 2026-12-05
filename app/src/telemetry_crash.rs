//! A bounded, read-only Event 1000 query; only a timestamp and exception code leave the child.

const MAX_OUTPUT: usize = 4096;
const MAX_TIMESTAMP: u64 = 9_007_199_254_740_991;

#[derive(Debug, PartialEq)]
struct Crash {
    unix_ms: u64,
    exception_code: i32,
}

fn parse_output(output: &[u8], since: u64, until: u64) -> Option<Crash> {
    if output.len() >= MAX_OUTPUT || !output.is_ascii() {
        return None;
    }
    let text = std::str::from_utf8(output).ok()?;
    let text = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text);
    let (timestamp, code) = text.split_once(' ')?;
    if timestamp.is_empty() || !timestamp.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let digits = code.strip_prefix('-').unwrap_or(code);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let unix_ms = timestamp.parse::<u64>().ok()?;
    let exception_code = code.parse::<i32>().ok()?;
    if unix_ms > MAX_TIMESTAMP || unix_ms < since || unix_ms > until || exception_code == i32::MIN {
        return None;
    }
    Some(Crash {
        unix_ms,
        exception_code,
    })
}

/// Invoked only by the background recovery worker; never during main-thread startup.
#[cfg(windows)]
pub fn enrich(report: &mut writepilot_core::telemetry::Report) {
    if !report.previous_unclean {
        return;
    }
    let Some(output) = query(report.started_ms, report.observed_ms) else {
        return;
    };
    let Some(crash) = parse_output(&output, report.started_ms, report.observed_ms) else {
        return;
    };
    report.push(
        &serde_json::json!({"event":"process_exit", "unix_ms":crash.unix_ms,
        "exception_code":crash.exception_code}),
    );
}

// The path and times are environment values, never executable PowerShell text. Named XML data is
// inspected only inside the child: neither Message, XML, paths nor raw errors go to stdout/stderr.
#[cfg(windows)]
const QUERY: &str = r#"
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
try {
    $since = [DateTimeOffset]::FromUnixTimeMilliseconds([long]$env:WRITEPILOT_CRASH_SINCE)
    $until = [DateTimeOffset]::FromUnixTimeMilliseconds([long]$env:WRITEPILOT_CRASH_UNTIL)
    # Windows PowerShell 5.1 interprets these filter values as local clock times.
    $events = Get-WinEvent -FilterHashtable @{LogName='Application'; ProviderName='Application Error'; Id=1000; StartTime=$since.LocalDateTime; EndTime=$until.LocalDateTime} -MaxEvents 100 -ErrorAction Stop
    foreach ($record in $events) {
        try {
            $xml = [xml]$record.ToXml()
            $path = $null
            $code = $null
            foreach ($datum in $xml.Event.EventData.Data) {
                if ($datum.Name -ceq 'AppPath') { $path = [string]$datum.InnerText }
                if ($datum.Name -ceq 'ExceptionCode') { $code = [string]$datum.InnerText }
            }
            if (![string]::Equals($path, $env:WRITEPILOT_CRASH_EXE, [StringComparison]::OrdinalIgnoreCase)) { continue }
            if ($code -cnotmatch '\A(?:0x)?[0-9a-fA-F]{1,8}\z') { continue }
            $unsigned = [Convert]::ToUInt32(($code -replace '\A0x',''), 16)
            $signed = [BitConverter]::ToInt32([BitConverter]::GetBytes($unsigned), 0)
            $stamp = ([DateTimeOffset]$record.TimeCreated.ToUniversalTime()).ToUnixTimeMilliseconds()
            [Console]::Write($stamp.ToString([Globalization.CultureInfo]::InvariantCulture) + ' ' + $signed.ToString([Globalization.CultureInfo]::InvariantCulture))
            break
        } finally { $record.Dispose() }
    }
} catch { }
"#;

#[cfg(windows)]
fn query(since: u64, until: u64) -> Option<Vec<u8>> {
    use std::os::windows::{ffi::OsStringExt, process::CommandExt};
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::Duration;
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;

    let exe = std::env::current_exe().ok()?;
    let mut directory = [0u16; 32768];
    let length = unsafe { GetSystemDirectoryW(Some(&mut directory)) } as usize;
    if length == 0 || length >= directory.len() {
        return None;
    }
    let powershell = PathBuf::from(std::ffi::OsString::from_wide(&directory[..length]))
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let mut command = Command::new(powershell);
    command
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            QUERY,
        ])
        .env("WRITEPILOT_CRASH_EXE", exe)
        .env("WRITEPILOT_CRASH_SINCE", since.to_string())
        .env("WRITEPILOT_CRASH_UNTIL", until.to_string())
        .creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    bounded_query(command, Duration::from_secs(8))
}

fn bounded_query(
    mut command: std::process::Command,
    timeout: std::time::Duration,
) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::process::Stdio;
    use std::sync::mpsc::{self, TryRecvError};
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + timeout;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::sync_channel(1);
    let reader = std::thread::Builder::new()
        .name("crash-query-output".into())
        .spawn(move || {
            let mut output = Vec::new();
            let result = stdout.take(MAX_OUTPUT as u64).read_to_end(&mut output);
            let _ = tx.send((result.is_ok() && output.len() < MAX_OUTPUT).then_some(output));
        });
    if reader.is_err() {
        let _ = child.kill();
        return None;
    }
    let mut output = None;
    loop {
        if output.is_none() {
            match rx.try_recv() {
                Ok(Some(bytes)) => output = Some(bytes),
                Ok(None) | Err(TryRecvError::Disconnected) => break,
                Err(TryRecvError::Empty) => {}
            }
        }
        match child.try_wait() {
            Ok(Some(status)) if !status.success() => return None,
            Ok(Some(_)) if output.is_some() => return output,
            Err(_) => break,
            _ => {}
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // Kill only the process we created. No process-name matching, shell taskkill or unbounded wait.
    let _ = child.kill();
    let _ = child.try_wait();
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_corruption_code_retains_all_unsigned_bits_as_signed_i32() {
        let crash = parse_output(
            b"1794700000123 -1073740940\r\n",
            1794700000000,
            1794700000999,
        )
        .unwrap();
        assert_eq!(crash.unix_ms, 1794700000123);
        assert_eq!(crash.exception_code as u32, 0xc0000374);
    }

    #[test]
    fn output_rejects_private_strings_extra_fields_multiple_lines_and_oversize() {
        for raw in [
            b"".as_slice(),
            b"PRIVATE-PATH",
            b"12 -1 SECRET",
            b"12 -1\n13 -2\n",
            b"12 -1\nPRIVATE-MESSAGE",
            b"12 -1\0",
            b"12 -1\xff",
            b"+12 -1",
            b"12 +1",
        ] {
            assert!(parse_output(raw, 0, MAX_TIMESTAMP).is_none());
        }
        assert!(parse_output(&[b'0'; MAX_OUTPUT], 0, MAX_TIMESTAMP).is_none());
    }

    #[test]
    fn timestamp_and_exception_code_obey_session_and_report_bounds() {
        for raw in [
            b"9 -1".as_slice(),
            b"21 -1",
            b"12 -2147483648",
            b"12 2147483648",
            b"12 0xc0000374",
            b"12 NaN",
            b"9007199254740992 -1",
        ] {
            assert!(parse_output(raw, 10, 20).is_none());
        }
        assert_eq!(
            parse_output(b"10 -1\n", 10, 20),
            Some(Crash {
                unix_ms: 10,
                exception_code: -1
            })
        );
        assert_eq!(
            parse_output(b"20 2147483647", 10, 20),
            Some(Crash {
                unix_ms: 20,
                exception_code: i32::MAX
            })
        );
    }

    #[test]
    #[cfg(unix)]
    fn real_child_output_is_bounded_and_timeout_does_not_wait_for_eof() {
        use std::process::Command;
        use std::time::{Duration, Instant};
        let mut good = Command::new("/bin/sh");
        good.args(["-c", "printf '12 -1'"]);
        assert_eq!(
            bounded_query(good, Duration::from_secs(1)),
            Some(b"12 -1".to_vec())
        );
        let mut flood = Command::new("/bin/sh");
        flood.args(["-c", "while :; do printf '0123456789'; done"]);
        assert!(bounded_query(flood, Duration::from_secs(1)).is_none());
        let mut stalled = Command::new("/bin/sh");
        stalled.args(["-c", "while :; do :; done"]);
        let start = Instant::now();
        assert!(bounded_query(stalled, Duration::from_millis(80)).is_none());
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}
