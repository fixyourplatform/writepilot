//! Complete JSON records in the local technical journal, shared by application threads.
use std::{
    fs::OpenOptions,
    io::{self, Write},
    path::Path,
    sync::Mutex,
};

static APPEND: Mutex<()> = Mutex::new(());

pub fn append_bounded(path: &Path, line: &serde_json::Value, max_bytes: u64) -> io::Result<()> {
    append_record(path, line, Some(max_bytes))
}

fn append_record(path: &Path, line: &serde_json::Value, limit: Option<u64>) -> io::Result<()> {
    // Display formatting writes JSON in many fragments. Build the entire record before opening
    // the file, then protect even a short-write retry from another application thread's append.
    let mut bytes = serde_json::to_vec(line).map_err(io::Error::other)?;
    bytes.push(b'\n');
    let _guard = APPEND
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(limit) = limit {
        if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
        if std::fs::metadata(path).is_ok_and(|m| m.len() + bytes.len() as u64 > limit) {
            // A failed move (the previous segment held open by a reader on Windows) must not lose the record: it
            // goes to the current segment, and the next record tries the move again.
            let _ = std::fs::rename(path, path.with_extension("previous.jsonl"));
        }
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::HashSet,
        sync::{Arc, Barrier},
    };

    #[test]
    fn bounded_trace_keeps_the_previous_complete_segment() {
        let dir = std::env::temp_dir().join(format!("wp-trace-{}", std::process::id()));
        let path = dir.join("test.jsonl");
        for n in 1..=3 {
            append_bounded(&path, &serde_json::json!({"n":n}), 8).unwrap();
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"n\":3}\n");
        assert_eq!(std::fs::read_to_string(path.with_extension("previous.jsonl")).unwrap(), "{\"n\":2}\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_move_of_the_full_segment_keeps_the_record() {
        let dir = std::env::temp_dir().join(format!("wp-trace-blocked-{}", std::process::id()));
        let path = dir.join("app.log");
        // A non-empty directory in place of the previous segment: the move fails on every system.
        std::fs::create_dir_all(path.with_extension("previous.jsonl").join("x")).unwrap();
        for n in 1..=3 {
            append_bounded(&path, &serde_json::json!({"n":n}), 8).unwrap();
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_records_are_complete_parseable_and_present_exactly_once() {
        let dir = std::env::temp_dir().join(format!(
            "writepilot-journal-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("app.log");
        let barrier = Arc::new(Barrier::new(8));
        std::thread::scope(|scope| {
            for worker in 0..8 {
                let path = &path;
                let barrier = barrier.clone();
                scope.spawn(move || {
                    barrier.wait();
                    for record in 0..128 {
                        append_record(
                            path,
                            &serde_json::json!({"worker":worker,"record":record,
                            "event":"synthetic","status":"Готово 🟢","numbers":[1,2,3,4]}),
                            None,
                        )
                        .unwrap();
                    }
                });
            }
        });
        let bytes = std::fs::read(&path).unwrap();
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
        assert_eq!(bytes.last(), Some(&b'\n'));
        let text = String::from_utf8(bytes).unwrap();
        let mut seen = HashSet::new();
        for (index, line) in text.lines().enumerate() {
            let value: serde_json::Value = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("record {index} is interleaved: {e}"));
            assert_eq!(value["status"], "Готово 🟢");
            let key = (
                value["worker"].as_u64().unwrap(),
                value["record"].as_u64().unwrap(),
            );
            assert!(seen.insert(key), "duplicated record {key:?}");
        }
        assert_eq!(seen.len(), 8 * 128);
    }
}
