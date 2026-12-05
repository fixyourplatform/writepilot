#![cfg_attr(not(windows), allow(dead_code))]

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn valid(self) -> bool {
        self.w > 0
            && self.h > 0
            && self.x.checked_add(self.w).is_some()
            && self.y.checked_add(self.h).is_some()
    }

    pub fn contains(self, other: Self) -> bool {
        self.valid()
            && other.valid()
            && other.x >= self.x
            && other.y >= self.y
            && other.x + other.w <= self.x + self.w
            && other.y + other.h <= self.y + self.h
    }
}

pub struct Config {
    pub pid: u32,
    pub window: usize,
    pub rect: Rect,
    pub output: PathBuf,
    pub duration_ms: u64,
    pub budget_bytes: usize,
}

impl Config {
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self, String> {
        let mut options = std::collections::BTreeMap::new();
        let mut args = args.into_iter();
        while let Some(key) = args.next() {
            if ![
                "--pid",
                "--window",
                "--rect",
                "--desktop-test",
                "--synthetic-fixture",
                "--output",
                "--duration-ms",
                "--budget-mib",
            ]
            .contains(&key.as_str())
            {
                return Err("unknown argument; see example source for usage".into());
            }
            let value = args.next().ok_or("missing argument value")?;
            if options.insert(key, value).is_some() {
                return Err("duplicate argument".into());
            }
        }
        let required = |key| {
            options
                .get(key)
                .map(String::as_str)
                .ok_or("missing required scope or synthetic-fixture attestation")
        };
        if required("--desktop-test")? != "1" || required("--synthetic-fixture")? != "1" {
            return Err("both synthetic-fixture and desktop-test must be 1".into());
        }
        let pid: u32 = required("--pid")?.parse().map_err(|_| "invalid PID")?;
        let hwnd = required("--window")?;
        let window = match hwnd.strip_prefix("0x") {
            Some(hex) => usize::from_str_radix(hex, 16),
            None => hwnd.parse(),
        }
        .map_err(|_| "invalid HWND")?;
        if pid == 0 || window == 0 {
            return Err("PID and HWND must be nonzero".into());
        }
        let coords: Vec<i32> = required("--rect")?
            .split(',')
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| "invalid rectangle")?;
        let [x, y, w, h] = coords.as_slice() else {
            return Err("rectangle must be x,y,w,h".into());
        };
        let rect = Rect {
            x: *x,
            y: *y,
            w: *w,
            h: *h,
        };
        if !rect.valid()
            || rect.w > 2400
            || rect.h > 1200
            || i64::from(rect.w) * i64::from(rect.h) > 1_440_000
        {
            return Err("unsafe crop; maximum 2400x1200 and 1440000 pixels".into());
        }
        let output = PathBuf::from(required("--output")?);
        if !output.is_absolute()
            || output
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return Err(
                "output must be an absolute new local directory without parent components".into(),
            );
        }
        let duration_ms = options
            .get("--duration-ms")
            .map(String::as_str)
            .unwrap_or("3000")
            .parse::<u64>()
            .map_err(|_| "invalid duration")?;
        let budget_mib = options
            .get("--budget-mib")
            .map(String::as_str)
            .unwrap_or("256")
            .parse::<usize>()
            .map_err(|_| "invalid budget")?;
        if !(1..=5000).contains(&duration_ms) || !(8..=256).contains(&budget_mib) {
            return Err("duration must be 1..5000 ms, budget 8..256 MiB".into());
        }
        Ok(Self {
            pid,
            window,
            rect,
            output,
            duration_ms,
            budget_bytes: budget_mib * 1024 * 1024,
        })
    }
}

#[derive(Clone, Copy, Default)]
pub struct Meta {
    pub acquire_start_qpc: i64,
    pub acquire_end_qpc: i64,
    pub copy_end_qpc: i64,
    pub present_qpc: i64,
    pub mouse_qpc: i64,
    pub accumulated: u32,
    pub protected: bool,
    pub coalesced: bool,
    pub pixel_offset: Option<usize>,
}

pub struct Buffer {
    pub pixels: Vec<u8>,
    pub trace: Vec<Meta>,
    pub max_pixels: usize,
    pub max_trace: usize,
    pub dropped_updates: u64,
    pub desktop_updates: u64,
    pub cursor_only: u64,
}

impl Buffer {
    pub fn new(budget: usize, max_trace: usize) -> Result<Self, String> {
        let trace_bytes = max_trace
            .checked_mul(size_of::<Meta>())
            .ok_or("trace budget overflow")?;
        let max_pixels = budget
            .checked_sub(trace_bytes)
            .filter(|n| *n > 0)
            .ok_or("insufficient RAM budget")?;
        let mut pixels = Vec::new();
        let mut trace = Vec::new();
        pixels
            .try_reserve_exact(max_pixels)
            .map_err(|_| "pixel RAM allocation failed")?;
        trace
            .try_reserve_exact(max_trace)
            .map_err(|_| "trace RAM allocation failed")?;
        Ok(Self {
            pixels,
            trace,
            max_pixels,
            max_trace,
            dropped_updates: 0,
            desktop_updates: 0,
            cursor_only: 0,
        })
    }

    pub fn observe(&mut self, meta: Meta) -> Result<(), String> {
        if self.trace.len() == self.max_trace {
            return Err("trace budget exhausted".into());
        }
        if meta.present_qpc == 0 {
            if meta.accumulated != 0 {
                return Err("inconsistent cursor-only frame metadata".into());
            }
            self.cursor_only += 1;
        } else {
            if meta.accumulated == 0 {
                return Err("inconsistent desktop frame metadata".into());
            }
            self.desktop_updates += 1;
            self.dropped_updates += u64::from(meta.accumulated.saturating_sub(1));
        }
        self.trace.push(meta);
        Ok(())
    }
}

/// Copy only complete pixel rows, excluding driver padding; validate before mutation.
pub fn append_rows(
    dst: &mut Vec<u8>,
    src: &[u8],
    pitch: usize,
    stride: usize,
    height: usize,
    max: usize,
) -> Result<(), String> {
    let bytes = stride.checked_mul(height).ok_or("row size overflow")?;
    let required = height
        .checked_sub(1)
        .and_then(|n| n.checked_mul(pitch))
        .and_then(|n| n.checked_add(stride))
        .ok_or("invalid row layout")?;
    if stride == 0 || pitch < stride || src.len() < required {
        return Err("invalid mapped crop rows".into());
    }
    if dst.len().checked_add(bytes).is_none_or(|n| n > max) {
        return Err("pixel budget exhausted".into());
    }
    for y in 0..height {
        dst.extend_from_slice(&src[y * pitch..y * pitch + stride]);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_rejects_overflow_and_partial_monitor_bounds() {
        assert!(
            !Rect {
                x: i32::MAX,
                y: 0,
                w: 2,
                h: 1
            }
            .valid()
        );
        let monitor = Rect {
            x: -1920,
            y: 0,
            w: 1920,
            h: 1080,
        };
        assert!(monitor.contains(Rect {
            x: -100,
            y: 10,
            w: 100,
            h: 20
        }));
        assert!(!monitor.contains(Rect {
            x: -100,
            y: 10,
            w: 101,
            h: 20
        }));
        assert!(!monitor.contains(Rect {
            x: -100,
            y: 10,
            w: -1,
            h: 20
        }));
    }

    #[test]
    fn strict_cli_requires_synthetic_attestation_and_explicit_scope() {
        let output = if cfg!(windows) {
            r"C:\synthetic-only"
        } else {
            "/synthetic-only"
        };
        let args = [
            "--pid",
            "42",
            "--window",
            "0x123",
            "--rect",
            "-90,10,80,20",
            "--desktop-test",
            "1",
            "--synthetic-fixture",
            "1",
            "--output",
            output,
        ];
        let config = Config::parse(args.into_iter().map(String::from)).unwrap();
        assert_eq!(config.pid, 42);
        assert_eq!(config.window, 291);
        assert_eq!(config.rect.x, -90);
        assert_eq!(config.output, PathBuf::from(output));
        assert_eq!(config.duration_ms, 3000);
        assert_eq!(config.budget_bytes, 268435456);
        assert!(Config::parse(args[..8].iter().map(|x| x.to_string())).is_err());
        for extra in [
            ["--pid", "5"],
            ["--duration-ms", "5001"],
            ["--budget-mib", "257"],
            ["--synthetic-fixture", "0"],
            ["--unknown", "1"],
        ] {
            assert!(Config::parse(args.into_iter().chain(extra).map(String::from)).is_err());
        }
        let mut invalid = args.map(String::from);
        invalid[1] = "0".into();
        assert!(Config::parse(invalid).is_err());
    }

    #[test]
    fn trace_distinguishes_cursor_and_counts_unobserved_desktop_updates() {
        let mut buffer = Buffer::new(1024, 4).unwrap();
        buffer
            .observe(Meta {
                present_qpc: 99,
                accumulated: 1,
                ..Meta::default()
            })
            .unwrap();
        buffer
            .observe(Meta {
                present_qpc: 0,
                accumulated: 0,
                ..Meta::default()
            })
            .unwrap();
        buffer
            .observe(Meta {
                present_qpc: 111,
                accumulated: 4,
                ..Meta::default()
            })
            .unwrap();
        assert_eq!(buffer.dropped_updates, 3);
        assert_eq!(buffer.desktop_updates, 2);
        assert_eq!(buffer.cursor_only, 1);
    }

    #[test]
    fn buffering_never_exceeds_budget_or_loses_partial_rows() {
        let mut pixels = Vec::new();
        assert!(append_rows(&mut pixels, &[1, 2, 3, 4, 99, 99, 5, 6, 7, 8], 6, 4, 2, 8).is_ok());
        assert_eq!(pixels, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(append_rows(&mut pixels, &[9, 9, 9, 9], 4, 4, 1, 8).is_err());
        assert_eq!(pixels.len(), 8);
        assert!(append_rows(&mut Vec::new(), &[0; 9], 6, 4, 2, 10).is_err());
        assert!(append_rows(&mut Vec::new(), &[0; 8], 3, 4, 2, 8).is_err());
        assert!(Buffer::new(1, 1).is_err());
        let mut trace = Buffer::new(1024, 1).unwrap();
        trace.observe(Meta::default()).unwrap();
        assert!(trace.observe(Meta::default()).is_err());
        assert_eq!(trace.trace.len(), 1);
    }

    #[test]
    fn inconsistent_metadata_is_rejected_without_changing_counters() {
        let mut buffer = Buffer::new(1024, 4).unwrap();
        assert!(
            buffer
                .observe(Meta {
                    present_qpc: 0,
                    accumulated: 3,
                    ..Meta::default()
                })
                .is_err()
        );
        assert!(
            buffer
                .observe(Meta {
                    present_qpc: 5,
                    accumulated: 0,
                    ..Meta::default()
                })
                .is_err()
        );
        assert!(buffer.trace.is_empty());
        assert_eq!(buffer.dropped_updates, 0);
        assert_eq!(buffer.desktop_updates, 0);
        assert_eq!(buffer.cursor_only, 0);
    }
}
