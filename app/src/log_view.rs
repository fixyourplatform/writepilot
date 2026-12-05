//! Bounded, read-only view of the application's technical journal.
use std::io::{self, Read, Seek};
use std::path::Path;

pub const MAX_BYTES: usize = 128 * 1024;

#[derive(Debug, PartialEq)]
pub struct LogTail {
    pub text: String,
    pub truncated: bool,
}

pub fn read(path: &Path) -> io::Result<LogTail> {
    tail(&mut std::fs::File::open(path)?, MAX_BYTES)
}

fn tail(reader: &mut (impl Read + Seek), limit: usize) -> io::Result<LogTail> {
    // Snapshot the extent first: concurrent appends cannot make this read unbounded.
    let end = reader.seek(io::SeekFrom::End(0))?;
    let start = end.saturating_sub(limit as u64);
    reader.seek(io::SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity((end - start) as usize);
    reader.take(end - start).read_to_end(&mut bytes)?;
    // The byte cap can land inside a UTF-8 codepoint. Do not invent a replacement character for that cut.
    // Invalid/incomplete bytes elsewhere remain readable as U+FFFD (e.g. a concurrent final write).
    let first = if start > 0 {
        bytes.iter().take_while(|b| **b & 0xc0 == 0x80).count()
    } else {
        0
    };
    Ok(LogTail {
        text: String::from_utf8_lossy(&bytes[first..]).into_owned(),
        truncated: start > 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn complete_small_log_keeps_unicode_and_lines() {
        let mut input = Cursor::new("start\nВерсия: 1\n");
        assert_eq!(
            tail(&mut input, 128).unwrap(),
            LogTail {
                text: "start\nВерсия: 1\n".into(),
                truncated: false,
            }
        );
    }

    #[test]
    fn large_log_returns_latest_bytes_and_reports_omission() {
        let mut input = Cursor::new("old entry\nlatest entry\n");
        assert_eq!(
            tail(&mut input, 13).unwrap(),
            LogTail {
                text: "latest entry\n".into(),
                truncated: true,
            }
        );
    }

    #[test]
    fn tail_never_starts_inside_a_multibyte_character() {
        let mut input = Cursor::new("абв");
        assert_eq!(
            tail(&mut input, 5).unwrap(),
            LogTail {
                text: "бв".into(),
                truncated: true,
            }
        );
    }

    #[test]
    fn empty_log_is_a_successful_empty_view() {
        assert_eq!(
            tail(&mut Cursor::new([]), 128).unwrap(),
            LogTail {
                text: String::new(),
                truncated: false,
            }
        );
    }

    #[test]
    fn malformed_or_concurrently_incomplete_utf8_remains_readable() {
        let mut input = Cursor::new(b"event\n\xfftail\xd0");
        assert_eq!(tail(&mut input, 128).unwrap().text, "event\n�tail�");
    }

    #[test]
    fn old_bytes_are_not_read_into_memory() {
        struct Counted {
            source: Cursor<Vec<u8>>,
            read: usize,
        }
        impl Read for Counted {
            fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                let n = self.source.read(bytes)?;
                self.read += n;
                Ok(n)
            }
        }
        impl Seek for Counted {
            fn seek(&mut self, position: io::SeekFrom) -> io::Result<u64> {
                self.source.seek(position)
            }
        }
        let mut input = Counted {
            source: Cursor::new(vec![b'x'; 2 * MAX_BYTES]),
            read: 0,
        };
        let result = tail(&mut input, MAX_BYTES).unwrap();
        assert_eq!(result.text.len(), MAX_BYTES);
        assert_eq!(input.read, MAX_BYTES);
        assert!(result.truncated);
    }

    #[test]
    fn concurrent_append_cannot_extend_the_snapshot() {
        struct Appending(Cursor<Vec<u8>>);
        impl Read for Appending {
            fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                self.0.get_mut().extend_from_slice(b"new data");
                self.0.read(bytes)
            }
        }
        impl Seek for Appending {
            fn seek(&mut self, position: io::SeekFrom) -> io::Result<u64> {
                self.0.seek(position)
            }
        }
        let mut input = Appending(Cursor::new(b"old".to_vec()));
        assert_eq!(tail(&mut input, 128).unwrap().text, "old");
    }
}
