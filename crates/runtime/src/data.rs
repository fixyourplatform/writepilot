//! The personalization store behind [`DataStore`]: recorded texts, their
//! deletion and the Statistics counters. [`SqlStore`] is the real one over `writepilot_store` (SQLCipher); it builds on
//! Linux too, so it is tested there with a key in hand ([`SqlStore::open`]); on Windows the key lies under
//! DPAPI ([`SqlStore::open_protected`]).

use std::path::Path;

use writepilot_core::personal::profile::Writing;
use writepilot_core::personal::record::Sample;
use writepilot_core::stats::{Count, Day};
use writepilot_store::{Key, Opened, Store, Unavailable, UnavailableReason};

/// Most stored texts read back for the profile, freshest first: far more than the strongest profile holds.
pub const PROFILE_TEXTS: usize = 500;

/// The store as the diagnostics and data screens show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreStatus {
    Ready,
    /// The database exists but cannot be read; nothing is recorded until «Delete All…» (`writepilot_store` contract).
    Unavailable(String),
    /// An operation failed; the message is SQLite's or the system's, never recorded text.
    Failed(String),
}

/// Where recorded texts and Statistics live.
pub trait DataStore {
    fn status(&self) -> StoreStatus;
    /// Records one text at `at_unix_s`.
    fn add(&mut self, sample: &Sample, at_unix_s: i64) -> Result<(), String>;
    /// The freshest texts for the profile and the store's generation they were read at.
    fn texts(&mut self) -> Result<(Vec<Writing>, i64), String>;
    /// Number of texts per app or site.
    fn counts(&mut self) -> Result<Vec<(String, u64)>, String>;
    /// Deletes the texts of one app or site ([`writepilot_core::personal::scope`]).
    fn delete_scope(&mut self, scope: &str) -> Result<u64, String>;
    /// «Delete All…»: every recorded text, with the database files and the key. Statistics are kept.
    fn delete_all(&mut self) -> Result<(), String>;
    fn add_stats(&mut self, day: Day, place: &str, count: Count) -> Result<(), String>;
    /// Counters of `from..=to`: day, app or site, words.
    fn stats(&mut self, from: Day, to: Day) -> Result<Vec<(Day, String, Count)>, String>;
}

/// `writepilot_store` behind [`DataStore`].
pub enum SqlStore {
    Ready(Store),
    Unavailable(Unavailable),
    /// «Delete All…» failed half-way: the old files may be gone and no new database could be made.
    Broken(String),
    /// The store could not be opened at all (a file error, the key could not be protected): nothing is recorded or
    /// counted; «Delete All…» opens it again with `reopen` and deletes what it finds.
    NotOpened {
        error: String,
        reopen: Box<dyn Fn() -> Result<SqlStore, String>>,
    },
}

fn reason(r: UnavailableReason) -> String {
    match r {
        UnavailableReason::KeyMissing => "the key file of the database is missing".into(),
        UnavailableReason::KeyUnreadable(code) => {
            format!("the key file cannot be decrypted for this Windows user (error {code:#x})")
        }
        UnavailableReason::KeyRejected => "the key does not open the database".into(),
        UnavailableReason::Damaged => "the database is damaged or of an unknown version".into(),
    }
}

impl SqlStore {
    fn from(opened: Opened) -> SqlStore {
        match opened {
            Opened::Ready(s) => SqlStore::Ready(s),
            Opened::Unavailable(u) => SqlStore::Unavailable(u),
        }
    }

    /// The store `open` gives; when it gives none, the store that remembers why and how to try again
    /// ([`SqlStore::NotOpened`]).
    pub fn open_or_retry(open: impl Fn() -> Result<SqlStore, String> + 'static) -> SqlStore {
        match open() {
            Ok(s) => s,
            Err(error) => SqlStore::NotOpened {
                error,
                reopen: Box::new(open),
            },
        }
    }

    /// The database at `path` under `key` (created when missing).
    pub fn open(path: &Path, key: &Key) -> Result<SqlStore, String> {
        Store::open(path, key)
            .map(SqlStore::from)
            .map_err(|e| e.to_string())
    }

    /// The database in the data directory with its key under DPAPI.
    #[cfg(windows)]
    pub fn open_protected(directory: &Path) -> Result<SqlStore, String> {
        Store::open_protected(directory)
            .map(SqlStore::from)
            .map_err(|e| e.to_string())
    }

    fn delete_all_with_snapshot(
        &mut self,
        snapshot: impl FnOnce(&Store) -> Result<Vec<writepilot_store::DayCount>, String>,
    ) -> Result<(), String> {
        if let SqlStore::NotOpened { error, reopen } = self {
            match reopen() {
                Ok(SqlStore::NotOpened { error: again, .. }) | Err(again) => {
                    *error = again.clone();
                    return Err(again);
                }
                Ok(opened) => *self = opened,
            }
        }
        // This snapshot must succeed while the old store and key are still
        // intact. A transient read failure cannot authorize their deletion.
        let kept = match self {
            SqlStore::Ready(store) => snapshot(store)?,
            _ => Vec::new(),
        };
        let key = Key::generate().map_err(|e| e.to_string())?;
        let old = std::mem::replace(self, SqlStore::Broken("Delete All did not finish".into()));
        let made = match old {
            SqlStore::Ready(s) => s.delete_all(key),
            SqlStore::Unavailable(u) => u.delete_all(key),
            SqlStore::Broken(e) => {
                *self = SqlStore::Broken(e.clone());
                return Err(e);
            }
            SqlStore::NotOpened { .. } => unreachable!("opened again above"),
        };
        match made {
            Ok(s) => {
                // statistics are numbers, not the user's text: they move into the new database
                let copied = kept
                    .iter()
                    .try_for_each(|c| s.add_stats(c.day, &c.place, c.completed, c.rewritten));
                *self = SqlStore::Ready(s);
                copied.map_err(|e| e.to_string())
            }
            Err(e) => {
                *self = SqlStore::Broken(e.to_string());
                Err(e.to_string())
            }
        }
    }
}

impl DataStore for SqlStore {
    fn status(&self) -> StoreStatus {
        match self {
            SqlStore::Ready(_) => StoreStatus::Ready,
            SqlStore::Unavailable(u) => StoreStatus::Unavailable(reason(u.reason())),
            SqlStore::Broken(e) => StoreStatus::Failed(e.clone()),
            SqlStore::NotOpened { error, .. } => {
                StoreStatus::Failed(format!("the database could not be opened: {error}"))
            }
        }
    }

    /// Nothing is recorded while the database cannot be read.
    fn add(&mut self, sample: &Sample, at_unix_s: i64) -> Result<(), String> {
        match self {
            SqlStore::Ready(s) => s
                .add(
                    &sample.app,
                    sample.domain.as_deref(),
                    &sample.scope,
                    &sample.text,
                    sample.accepted,
                    at_unix_s,
                )
                .map_err(|e| e.to_string()),
            _ => Ok(()),
        }
    }

    fn texts(&mut self) -> Result<(Vec<Writing>, i64), String> {
        match self {
            SqlStore::Ready(s) => {
                let t = s.texts(PROFILE_TEXTS).map_err(|e| e.to_string())?;
                let texts = t
                    .records
                    .into_iter()
                    .map(|r| Writing {
                        scope: r.scope,
                        text: r.text,
                        created: r.created,
                    })
                    .collect();
                Ok((texts, t.generation.value()))
            }
            _ => Ok((Vec::new(), i64::MIN)),
        }
    }

    fn counts(&mut self) -> Result<Vec<(String, u64)>, String> {
        match self {
            SqlStore::Ready(s) => s.counts().map_err(|e| e.to_string()),
            _ => Ok(Vec::new()),
        }
    }

    fn delete_scope(&mut self, scope: &str) -> Result<u64, String> {
        match self {
            SqlStore::Ready(s) => s.delete_scope(scope).map_err(|e| e.to_string()),
            _ => Ok(0),
        }
    }

    fn delete_all(&mut self) -> Result<(), String> {
        self.delete_all_with_snapshot(|store| store.stats(i64::MIN, i64::MAX).map_err(|e| e.to_string()))
    }

    fn add_stats(&mut self, day: Day, place: &str, count: Count) -> Result<(), String> {
        match self {
            SqlStore::Ready(s) => s
                .add_stats(day.days(), place, count.completed, count.rewritten)
                .map_err(|e| e.to_string()),
            _ => Ok(()),
        }
    }

    fn stats(&mut self, from: Day, to: Day) -> Result<Vec<(Day, String, Count)>, String> {
        match self {
            SqlStore::Ready(s) => Ok(s
                .stats(from.days(), to.days())
                .map_err(|e| e.to_string())?
                .into_iter()
                .map(|c| {
                    (
                        Day::from_days(c.day),
                        c.place,
                        Count {
                            completed: c.completed,
                            rewritten: c.rewritten,
                        },
                    )
                })
                .collect()),
            _ => Ok(Vec::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let d = std::env::temp_dir().join(format!(
            "writepilot-runtime-data-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn sample(scope: &str, text: &str) -> Sample {
        Sample {
            app: scope.into(),
            domain: None,
            scope: scope.into(),
            text: text.into(),
            accepted: true,
        }
    }

    #[test]
    fn failed_statistics_snapshot_leaves_the_source_database_and_key_usable() {
        let d = dir();
        let path = d.join("p.db");
        let key = Key::from_bytes([9; 32]);
        let mut store = SqlStore::open(&path, &key).unwrap();
        store.add(&sample("notepad", "synthetic source text that must survive a failed preflight"), 200).unwrap();
        let day = Day::from_days(20_404);
        let count = Count { completed: 13, rewritten: 7 };
        store.add_stats(day, "notepad", count).unwrap();
        let before = std::fs::read(&path).unwrap();
        let texts = store.texts().unwrap();

        // Only the stats read fails; the real SQLCipher store and destructive
        // reset remain in the path under test.
        let error = store.delete_all_with_snapshot(|_| Err("synthetic statistics read failure".into()));
        assert_eq!(error, Err("synthetic statistics read failure".into()));
        assert_eq!(store.status(), StoreStatus::Ready);
        assert_eq!(std::fs::read(&path).unwrap(), before, "no database reset or key rotation before a successful snapshot");
        assert_eq!(store.texts().unwrap(), texts);
        assert_eq!(store.stats(day, day).unwrap(), [(day, "notepad".into(), count)]);
        drop(store);

        // It must still open under the original key, and a later ordinary
        // Delete All must succeed while retaining the original counters.
        let mut reopened = SqlStore::open(&path, &key).unwrap();
        assert_eq!(reopened.status(), StoreStatus::Ready);
        assert_eq!(reopened.texts().unwrap(), texts);
        reopened.delete_all().unwrap();
        assert!(reopened.texts().unwrap().0.is_empty());
        assert_eq!(reopened.stats(day, day).unwrap(), [(day, "notepad".into(), count)]);
        drop(reopened);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn delete_all_removes_the_texts_and_keeps_the_statistics() {
        let d = dir();
        let mut s = SqlStore::open(&d.join("p.db"), &Key::from_bytes([7; 32])).unwrap();
        assert_eq!(s.status(), StoreStatus::Ready);
        s.add(
            &sample("notepad", "a recorded text long enough to keep"),
            100,
        )
        .unwrap();
        s.add(
            &sample("chrome", "another recorded text from the browser"),
            200,
        )
        .unwrap();
        let day = Day::from_days(20_404);
        let count = Count {
            completed: 3,
            rewritten: 2,
        };
        s.add_stats(day, "notepad", count).unwrap();
        let (texts, before) = s.texts().unwrap();
        assert_eq!(texts.len(), 2);
        assert_eq!(
            texts[0].text, "another recorded text from the browser",
            "freshest first"
        );
        assert_eq!(s.delete_scope("chrome").unwrap(), 1);
        assert_eq!(s.counts().unwrap(), [("notepad".to_string(), 1)]);

        s.delete_all().unwrap();
        let (texts, after) = s.texts().unwrap();
        assert!(texts.is_empty());
        assert!(
            after > before,
            "texts read before the deletion are outdated"
        );
        assert_eq!(
            s.stats(day, day).unwrap(),
            [(day, "notepad".to_string(), count)]
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_database_the_key_does_not_open_records_nothing_until_delete_all() {
        let d = dir();
        let path = d.join("p.db");
        drop(SqlStore::open(&path, &Key::from_bytes([1; 32])).unwrap());
        let mut s = SqlStore::open(&path, &Key::from_bytes([2; 32])).unwrap();
        assert!(matches!(s.status(), StoreStatus::Unavailable(_)));
        s.add(
            &sample("notepad", "text that must not be written anywhere"),
            1,
        )
        .unwrap();
        assert_eq!(s.texts().unwrap().0, []);
        s.delete_all().unwrap();
        assert_eq!(s.status(), StoreStatus::Ready);
        s.add(&sample("notepad", "a new text after Delete All"), 2)
            .unwrap();
        assert_eq!(s.counts().unwrap(), [("notepad".to_string(), 1)]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_store_that_did_not_open_says_why_and_delete_all_opens_it_again() {
        let d = dir();
        let path = d.join("p.db");
        let tries = std::rc::Rc::new(std::cell::Cell::new(0));
        let counter = tries.clone();
        let mut s = SqlStore::open_or_retry(move || {
            counter.set(counter.get() + 1);
            if counter.get() < 3 {
                return Err("file error: the file is locked".into());
            }
            SqlStore::open(&path, &Key::from_bytes([3; 32]))
        });
        assert_eq!(
            s.status(),
            StoreStatus::Failed(
                "the database could not be opened: file error: the file is locked".into()
            )
        );
        s.add(&sample("notepad", "text while nothing is open"), 1)
            .unwrap();
        assert_eq!(s.counts().unwrap(), []);
        // still locked: the reason stays, nothing is made
        assert_eq!(
            s.delete_all().unwrap_err(),
            "file error: the file is locked"
        );
        assert!(matches!(s.status(), StoreStatus::Failed(_)));
        // free again: Delete All opens it and starts empty
        s.delete_all().unwrap();
        assert_eq!(tries.get(), 3);
        assert_eq!(s.status(), StoreStatus::Ready);
        s.add(&sample("notepad", "a text recorded after the store opened"), 2)
            .unwrap();
        assert_eq!(s.counts().unwrap(), [("notepad".to_string(), 1)]);
        let _ = std::fs::remove_dir_all(&d);
    }
}
