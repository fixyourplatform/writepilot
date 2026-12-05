//! The personalization store: recorded texts in a local SQLCipher database. The profile is not
//! stored: the application builds it in memory from [`Store::texts`] when a field is entered
//! (`writepilot_core::personal::profile`), so deleting texts deletes the profile with them.
//!
//! SQLCipher 4.20 with its libtomcrypt provider is compiled into the crate. The key is 32
//! random bytes; on Windows it lies next to the database only as a DPAPI blob of the current user
//! ([`Store::open_protected`]). [`Store::open`] takes a ready key (it is how the tests run without Windows).
//!
//! A database whose key cannot be had or does not fit is [`Opened::Unavailable`]: nothing is created or
//! overwritten and nothing is recorded until the user chooses "Delete All…" ([`Unavailable::delete_all`]).
//! Turning recording off deletes nothing; this crate has no such switch.

mod key;
mod sqlite;

#[cfg(windows)]
mod dpapi;

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub use key::{KEY_LEN, Key};
use sqlite::{Connection, OpenMode, SQLITE_CORRUPT, SQLITE_ERROR, SQLITE_NOTADB, Step};

/// Database file name inside the data directory.
pub const DATABASE_FILE: &str = "personalization.db";
/// Key blob file name inside the data directory (Windows).
pub const KEY_FILE: &str = "personalization.key";

/// Schema version kept in `meta`.
const SCHEMA_VERSION: i64 = 1;

/// Statistics: words per local day (days since 1970-01-01) and app or site. Only numbers, never text.
const STATS_TABLE: &str = "CREATE TABLE IF NOT EXISTS stats(
    day INTEGER NOT NULL,
    place TEXT NOT NULL,
    completed INTEGER NOT NULL,
    rewritten INTEGER NOT NULL,
    PRIMARY KEY(day, place));";

/// Files SQLite may keep next to the database.
const SIDE_SUFFIXES: [&str; 3] = ["-journal", "-wal", "-shm"];

/// Store errors. SQLite errors carry SQLite's code and message, never a key or recorded text.
#[derive(Debug)]
pub enum StoreError {
    Sqlite {
        code: i32,
        message: String,
    },
    Io(io::Error),
    /// The operating system's random generator failed.
    Random,
    /// CryptProtectData failed with this Windows error code.
    Protect(u32),
    /// The path cannot be passed to SQLite (not UTF-8, or has NUL).
    PathNotUtf8,
    /// A value longer than SQLite's API takes.
    TooLong,
    /// A precise maintenance operation could not revalidate its inspected snapshot. No rows changed.
    Conflict(&'static str),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StoreError::Sqlite { code, message } => write!(f, "SQLite error {code}: {message}"),
            StoreError::Io(e) => write!(f, "file error: {e}"),
            StoreError::Random => f.write_str("the system random generator failed"),
            StoreError::Protect(code) => write!(f, "CryptProtectData failed with error {code}"),
            StoreError::PathNotUtf8 => f.write_str("the database path is not valid UTF-8"),
            StoreError::TooLong => f.write_str("value too long"),
            StoreError::Conflict(reason) => write!(f, "store snapshot conflict: {reason}"),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            StoreError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for StoreError {
    fn from(e: io::Error) -> Self {
        StoreError::Io(e)
    }
}

/// Why an existing database cannot be opened.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UnavailableReason {
    /// The database exists but its key file does not.
    KeyMissing,
    /// The key file does not decrypt for this Windows user (another account, a moved profile, damage); the
    /// Windows error code.
    KeyUnreadable(u32),
    /// The key does not decrypt the database.
    KeyRejected,
    /// The key fits but the database is not one this build can read: a file left empty by an interrupted
    /// creation, a damaged or truncated file, no schema or an unknown schema version.
    Damaged,
}

/// Result of opening the store.
#[derive(Debug)]
pub enum Opened {
    Ready(Store),
    Unavailable(Unavailable),
}

/// An existing database that cannot be read. Its files stay as they are until [`Unavailable::delete_all`].
#[derive(Debug)]
pub struct Unavailable {
    reason: UnavailableReason,
    database: PathBuf,
    #[cfg(windows)]
    key_file: Option<PathBuf>,
}

impl Unavailable {
    #[must_use]
    pub fn reason(&self) -> UnavailableReason {
        self.reason
    }

    /// "Delete All…": removes the database with its journal files (and, for a store under DPAPI, the key file)
    /// and starts an empty database under `new_key`, protecting it under DPAPI first when the store was opened
    /// with [`Store::open_protected`].
    ///
    /// The old generation cannot be read, so the new database starts at the current time in microseconds: above
    /// any counter a database reached by deletions, and above the start of an earlier reset.
    pub fn delete_all(self, new_key: Key) -> Result<Store, StoreError> {
        let generation = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX));
        reset(
            &self.database,
            #[cfg(windows)]
            self.key_file.as_deref(),
            &new_key,
            generation,
        )
    }
}

/// Removes the database, its journal files and (under DPAPI) the key file, then makes a new pair under `new_key`
/// whose generation starts at `generation`.
fn reset(
    database: &Path,
    #[cfg(windows)] key_file: Option<&Path>,
    new_key: &Key,
    generation: i64,
) -> Result<Store, StoreError> {
    remove_database_files(database)?;
    #[cfg(windows)]
    if let Some(key_file) = key_file {
        remove_if_present(key_file)?;
        // The key file first: a database without its key could only be deleted.
        write_key_file(key_file, new_key)?;
    }
    #[allow(unused_mut)]
    let mut store = Store::create(database, new_key, generation)?;
    #[cfg(windows)]
    {
        store.key_file = key_file.map(Path::to_path_buf);
    }
    Ok(store)
}

/// A recorded text as [`Store::texts`] returns it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Recorded {
    pub scope: String,
    pub text: String,
    pub accepted: bool,
    /// Unix seconds.
    pub created: i64,
}

/// One statistics counter as [`Store::stats`] returns it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DayCount {
    /// Days since 1970-01-01 (the user's local date).
    pub day: i64,
    pub place: String,
    pub completed: u64,
    pub rewritten: u64,
}

/// Counter of deletions. Texts read at an older generation than [`Store::generation`] may hold deleted text: the
/// application drops them instead of building a profile from them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Generation(i64);

impl Generation {
    /// The number, for the application to hand to `Suggester::set_writing` and `delete_writing` with the texts.
    #[must_use]
    pub fn value(&self) -> i64 {
        self.0
    }
}

/// The freshest texts and the generation they were read at.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Texts {
    pub generation: Generation,
    pub records: Vec<Recorded>,
}

/// An open, readable store.
#[derive(Debug)]
pub struct Store {
    connection: Connection,
    path: PathBuf,
    /// The DPAPI key file when the store was opened with [`Store::open_protected`].
    #[cfg(windows)]
    key_file: Option<PathBuf>,
}

impl fmt::Debug for Connection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Connection")
    }
}

impl Store {
    /// Opens the database at `path` with `key`, creating it when the file does not exist.
    pub fn open(path: &Path, key: &Key) -> Result<Opened, StoreError> {
        if !exists(path)? {
            remove_database_files(path)?;
            return Ok(Opened::Ready(Store::create(path, key, 0)?));
        }
        Ok(match Store::open_existing(path, key)? {
            Ok(store) => Opened::Ready(store),
            Err(reason) => Opened::Unavailable(Unavailable {
                reason,
                database: path.to_path_buf(),
                #[cfg(windows)]
                key_file: None,
            }),
        })
    }

    /// Opens the store in `directory`: [`DATABASE_FILE`] with its key in [`KEY_FILE`] under DPAPI. Without a
    /// database a new key and database are made.
    #[cfg(windows)]
    pub fn open_protected(directory: &Path) -> Result<Opened, StoreError> {
        fs::create_dir_all(directory)?;
        let database = directory.join(DATABASE_FILE);
        let key_file = directory.join(KEY_FILE);
        if !exists(&database)? {
            remove_database_files(&database)?;
            let key = Key::generate()?;
            // The key file first: a database without its key could only be deleted.
            write_key_file(&key_file, &key)?;
            let mut store = Store::create(&database, &key, 0)?;
            store.key_file = Some(key_file);
            return Ok(Opened::Ready(store));
        }
        let unavailable = |reason| {
            Opened::Unavailable(Unavailable {
                reason,
                database: database.clone(),
                key_file: Some(key_file.clone()),
            })
        };
        let blob = match fs::read(&key_file) {
            Ok(blob) => blob,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(unavailable(UnavailableReason::KeyMissing));
            }
            Err(e) => return Err(e.into()),
        };
        let key = match dpapi::unprotect_key(&blob) {
            Ok(key) => key,
            Err(code) => return Ok(unavailable(UnavailableReason::KeyUnreadable(code))),
        };
        Ok(match Store::open_existing(&database, &key)? {
            Ok(mut store) => {
                store.key_file = Some(key_file);
                Opened::Ready(store)
            }
            Err(reason) => unavailable(reason),
        })
    }

    fn open_existing(
        path: &Path,
        key: &Key,
    ) -> Result<Result<Store, UnavailableReason>, StoreError> {
        let connection = Connection::open(path, OpenMode::Existing)?;
        if let Err(e) = apply_key(&connection, key) {
            return match e {
                StoreError::Sqlite { code, .. } if code & 0xff == SQLITE_NOTADB => {
                    Ok(Err(UnavailableReason::KeyRejected))
                }
                e => damaged_or(e),
            };
        }
        let checked = configure(&connection).and_then(|()| read_meta_int(&connection, "schema"));
        match checked {
            Ok(Some(SCHEMA_VERSION)) => {
                // A database made before the statistics table gets it; the table only adds, so the schema stays.
                connection.exec(STATS_TABLE)?;
                Ok(Ok(Store {
                    connection,
                    path: path.to_path_buf(),
                    #[cfg(windows)]
                    key_file: None,
                }))
            }
            // A missing or unknown schema version: not a database of this build.
            Ok(_) => Ok(Err(UnavailableReason::Damaged)),
            Err(e) => damaged_or(e),
        }
    }

    /// Makes a new database at `path` (its files must be gone) whose generation starts at `generation`.
    fn create(path: &Path, key: &Key, generation: i64) -> Result<Store, StoreError> {
        let made = (|| {
            let connection = Connection::open(path, OpenMode::Create)?;
            apply_key(&connection, key)?;
            configure(&connection)?;
            connection.exec(&format!(
                "BEGIN IMMEDIATE;
                 CREATE TABLE meta(key TEXT PRIMARY KEY, value);
                 CREATE TABLE records(
                     id INTEGER PRIMARY KEY,
                     app TEXT NOT NULL,
                     domain TEXT NULL,
                     scope TEXT NOT NULL,
                     text TEXT NOT NULL,
                     accepted INTEGER NOT NULL,
                     created INTEGER NOT NULL);
                 CREATE INDEX records_scope ON records(scope);
                 CREATE INDEX records_created ON records(created);
                 INSERT INTO meta(key, value) VALUES('schema', {SCHEMA_VERSION}), ('generation', {generation});
                 {STATS_TABLE}
                 COMMIT;"
            ))?;
            Ok(Store {
                connection,
                path: path.to_path_buf(),
                #[cfg(windows)]
                key_file: None,
            })
        })();
        if made.is_err() {
            // A half-made file would later read as a damaged database. Best effort: the first error is reported.
            let _ = remove_database_files(path);
        }
        made
    }

    /// Path of the database file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Records one text. `scope` is the domain when there is one, otherwise the app; `at` is Unix seconds.
    pub fn add(
        &self,
        app: &str,
        domain: Option<&str>,
        scope: &str,
        text: &str,
        accepted: bool,
        at: i64,
    ) -> Result<(), StoreError> {
        let mut stmt = self.connection.prepare(
            "INSERT INTO records(app, domain, scope, text, accepted, created) VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        stmt.bind_text(1, app)?;
        match domain {
            Some(domain) => stmt.bind_text(2, domain)?,
            None => stmt.bind_null(2)?,
        }
        stmt.bind_text(3, scope)?;
        stmt.bind_text(4, text)?;
        stmt.bind_int64(5, i64::from(accepted))?;
        stmt.bind_int64(6, at)?;
        stmt.run()
    }

    /// Number of records per scope (app or site), sorted by scope.
    pub fn counts(&self) -> Result<Vec<(String, u64)>, StoreError> {
        let mut stmt = self
            .connection
            .prepare("SELECT scope, count(*) FROM records GROUP BY scope ORDER BY scope")?;
        let mut counts = Vec::new();
        while stmt.step()? == Step::Row {
            counts.push((
                stmt.column_text(0),
                u64::try_from(stmt.column_int64(1)).unwrap_or(0),
            ));
        }
        Ok(counts)
    }

    /// Deletes the records of one scope and starts a new generation. Returns the records deleted.
    pub fn delete_scope(&self, scope: &str) -> Result<u64, StoreError> {
        self.write(|c| {
            let mut stmt = c.prepare("DELETE FROM records WHERE scope = ?1")?;
            stmt.bind_text(1, scope)?;
            stmt.run()?;
            drop(stmt);
            let deleted = c.changes();
            c.exec("UPDATE meta SET value = value + 1 WHERE key = 'generation';")?;
            Ok(deleted)
        })
    }

    /// "Delete All…": closes the database, removes it with its journal files (and, under DPAPI, the key file) and
    /// starts an empty database under `new_key`. Deleting rows would leave the old key able to read journal and
    /// freed-page remains on disk; with the files and the key gone nothing of the old data stays readable.
    ///
    /// The new database continues the generation one above the old one, so texts read before stay outdated.
    pub fn delete_all(self, new_key: Key) -> Result<Store, StoreError> {
        let generation = self.generation()?.0.saturating_add(1);
        let Store {
            connection,
            path,
            #[cfg(windows)]
            key_file,
        } = self;
        drop(connection);
        reset(
            &path,
            #[cfg(windows)]
            key_file.as_deref(),
            &new_key,
            generation,
        )
    }

    /// Up to `limit` texts, freshest first, with the generation they were read at.
    pub fn texts(&self, limit: usize) -> Result<Texts, StoreError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.transaction("BEGIN;", |c| {
            let generation = Generation(read_meta_int(c, "generation")?.unwrap_or(0));
            let mut stmt =
                c.prepare("SELECT scope, text, accepted, created FROM records ORDER BY created DESC, id DESC LIMIT ?1")?;
            stmt.bind_int64(1, limit)?;
            let mut records = Vec::new();
            while stmt.step()? == Step::Row {
                records.push(Recorded {
                    scope: stmt.column_text(0),
                    text: stmt.column_text(1),
                    accepted: stmt.column_int64(2) != 0,
                    created: stmt.column_int64(3),
                });
            }
            Ok(Texts { generation, records })
        })
    }

    /// Reads only literal desktop app/text matches at or after `since`, with a consistent generation.
    /// `app` must equal the recorded scope and domain must be NULL. No wildcard matching or public SQL
    /// access is exposed; this supports reviewing a finite set of known maintenance candidates without
    /// reading unrelated writing. Duplicate rows remain visible; duplicate requested pairs are rejected.
    pub fn exact_texts_since(&self, since: i64, scoped_texts: &[(&str, &str)]) -> Result<Texts, StoreError> {
        self.transaction("BEGIN;", |c| {
            let generation = Generation(read_meta_int(c, "generation")?.unwrap_or(0));
            let mut seen = std::collections::BTreeSet::new();
            let mut records = Vec::new();
            for &(scope, text) in scoped_texts {
                if !seen.insert((scope, text)) { return Err(StoreError::Conflict("duplicate exact candidate")); }
                let mut stmt = c.prepare("SELECT scope, text, accepted, created FROM records
                    WHERE app = ?1 AND scope = ?1 AND domain IS NULL AND text = ?2 AND created >= ?3
                    ORDER BY created DESC, id DESC")?;
                stmt.bind_text(1, scope)?;
                stmt.bind_text(2, text)?;
                stmt.bind_int64(3, since)?;
                while stmt.step()? == Step::Row {
                    if records.len() >= 10_000 { return Err(StoreError::Conflict("too many exact candidates")); }
                    records.push(Recorded { scope: stmt.column_text(0), text: stmt.column_text(1),
                        accepted: stmt.column_int64(2) != 0, created: stmt.column_int64(3) });
                }
            }
            Ok(Texts { generation, records })
        })
    }

    /// Deletes only individually inspected desktop tuples in one transaction. Each expected tuple
    /// must match exactly one row (app == scope, domain NULL, text, created, accepted). Missing,
    /// changed, duplicate, or generation-stale candidates roll back the entire operation. A successful
    /// nonempty deletion advances generation once, invalidating previously built personalization.
    pub fn delete_exact_texts(&self, expected_generation: Generation, expected: &[Recorded]) -> Result<u64, StoreError> {
        self.write(|c| {
            if read_meta_int(c, "generation")? != Some(expected_generation.0) {
                return Err(StoreError::Conflict("generation changed"));
            }
            if expected.is_empty() { return Ok(0); }
            if expected_generation.0 == i64::MAX { return Err(StoreError::Conflict("generation cannot advance")); }
            let mut seen = std::collections::BTreeSet::new();
            for record in expected {
                if !seen.insert((&record.scope, &record.text, record.accepted, record.created)) {
                    return Err(StoreError::Conflict("duplicate selected tuple"));
                }
                let bind = |stmt: &mut sqlite::Statement<'_>| -> Result<(), StoreError> {
                    stmt.bind_text(1, &record.scope)?;
                    stmt.bind_text(2, &record.text)?;
                    stmt.bind_int64(3, record.created)?;
                    stmt.bind_int64(4, i64::from(record.accepted))
                };
                let mut count = c.prepare("SELECT count(*) FROM records
                    WHERE app = ?1 AND scope = ?1 AND domain IS NULL AND text = ?2 AND created = ?3 AND accepted = ?4")?;
                bind(&mut count)?;
                if count.step()? != Step::Row || count.column_int64(0) != 1 {
                    return Err(StoreError::Conflict("selected tuple is missing, changed, or ambiguous"));
                }
                drop(count);
                let mut delete = c.prepare("DELETE FROM records
                    WHERE app = ?1 AND scope = ?1 AND domain IS NULL AND text = ?2 AND created = ?3 AND accepted = ?4")?;
                bind(&mut delete)?;
                delete.run()?;
                drop(delete);
                if c.changes() != 1 { return Err(StoreError::Conflict("selected tuple changed during deletion")); }
            }
            c.exec("UPDATE meta SET value = value + 1 WHERE key = 'generation';")?;
            if c.changes() != 1 { return Err(StoreError::Conflict("generation was not advanced")); }
            Ok(expected.len() as u64)
        })
    }

    /// Adds `completed` and `rewritten` words to the counter of `day` (days since 1970-01-01, local date) and `place`
    /// (the app or the site).
    pub fn add_stats(
        &self,
        day: i64,
        place: &str,
        completed: u64,
        rewritten: u64,
    ) -> Result<(), StoreError> {
        let mut stmt = self.connection.prepare(
            "INSERT INTO stats(day, place, completed, rewritten) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(day, place) DO UPDATE SET completed = completed + ?3, rewritten = rewritten + ?4",
        )?;
        stmt.bind_int64(1, day)?;
        stmt.bind_text(2, place)?;
        stmt.bind_int64(3, i64::try_from(completed).unwrap_or(i64::MAX))?;
        stmt.bind_int64(4, i64::try_from(rewritten).unwrap_or(i64::MAX))?;
        stmt.run()
    }

    /// The counters of days `from..=to` (days since 1970-01-01), by day, then place.
    pub fn stats(&self, from: i64, to: i64) -> Result<Vec<DayCount>, StoreError> {
        let mut stmt = self.connection.prepare(
            "SELECT day, place, completed, rewritten FROM stats WHERE day BETWEEN ?1 AND ?2 ORDER BY day, place",
        )?;
        stmt.bind_int64(1, from)?;
        stmt.bind_int64(2, to)?;
        let mut out = Vec::new();
        while stmt.step()? == Step::Row {
            out.push(DayCount {
                day: stmt.column_int64(0),
                place: stmt.column_text(1),
                completed: u64::try_from(stmt.column_int64(2)).unwrap_or(0),
                rewritten: u64::try_from(stmt.column_int64(3)).unwrap_or(0),
            });
        }
        Ok(out)
    }

    /// The current generation: texts whose [`Texts::generation`] differs were read before a deletion.
    pub fn generation(&self) -> Result<Generation, StoreError> {
        Ok(Generation(self.meta_int("generation")?.unwrap_or(0)))
    }

    fn meta_int(&self, key: &str) -> Result<Option<i64>, StoreError> {
        read_meta_int(&self.connection, key)
    }

    fn write<T>(
        &self,
        body: impl FnOnce(&Connection) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        self.transaction("BEGIN IMMEDIATE;", body)
    }

    fn transaction<T>(
        &self,
        begin: &str,
        body: impl FnOnce(&Connection) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let c = &self.connection;
        c.exec(begin)?;
        match body(c).and_then(|value| c.exec("COMMIT;").map(|()| value)) {
            Ok(value) => Ok(value),
            Err(e) => {
                // The first error is the one reported; a failed rollback leaves SQLite to roll back on close.
                let _ = c.exec("ROLLBACK;");
                Err(e)
            }
        }
    }
}

fn read_meta_int(c: &Connection, key: &str) -> Result<Option<i64>, StoreError> {
    let mut stmt = c.prepare("SELECT value FROM meta WHERE key = ?1")?;
    stmt.bind_text(1, key)?;
    Ok(if stmt.step()? == Step::Row && !stmt.column_is_null(0) {
        Some(stmt.column_int64(0))
    } else {
        None
    })
}

/// Gives SQLCipher the key before any other statement, then proves it with a read: as SQLCipher's "Testing the
/// Key" says, PRAGMA key succeeds even with a wrong key, the first read of the database is what fails.
fn apply_key(c: &Connection, key: &Key) -> Result<(), StoreError> {
    c.key(key.raw_key_text())?;
    c.exec("SELECT count(*) FROM sqlite_master;")
}

/// SQLite errors that mean "this file is not a readable database of ours" become [`UnavailableReason::Damaged`];
/// others (I/O, locking, memory) stay errors: they may pass, and the file is not to be given up for them.
fn damaged_or(e: StoreError) -> Result<Result<Store, UnavailableReason>, StoreError> {
    match e {
        StoreError::Sqlite { code, .. }
            if [SQLITE_ERROR, SQLITE_CORRUPT, SQLITE_NOTADB].contains(&(code & 0xff)) =>
        {
            Ok(Err(UnavailableReason::Damaged))
        }
        e => Err(e),
    }
}

fn configure(c: &Connection) -> Result<(), StoreError> {
    c.exec("PRAGMA secure_delete = ON; PRAGMA temp_store = MEMORY; PRAGMA journal_mode = DELETE;")
}

fn exists(path: &Path) -> Result<bool, StoreError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn remove_if_present(path: &Path) -> Result<(), StoreError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// The database and SQLite's files beside it. A journal left without its database must go too: SQLite would
/// otherwise roll it into the new file.
fn remove_database_files(path: &Path) -> Result<(), StoreError> {
    for suffix in SIDE_SUFFIXES {
        let mut side = path.as_os_str().to_owned();
        side.push(suffix);
        remove_if_present(Path::new(&side))?;
    }
    remove_if_present(path)
}

#[cfg(windows)]
fn write_key_file(path: &Path, key: &Key) -> Result<(), StoreError> {
    let blob = dpapi::protect_key(key)?;
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".new");
    let temporary = PathBuf::from(temporary);
    fs::write(&temporary, &blob)?;
    fs::rename(&temporary, path)?;
    Ok(())
}

#[cfg(test)]
mod tests;
