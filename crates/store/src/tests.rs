use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

#[test]
fn exact_desktop_candidates_and_deletion_preserve_other_apps_domains_and_times() {
    let dir = TempDir::new();
    let store = ready(Store::open(&dir.db(), &key(11)).unwrap());
    store.add("telegram", None, "telegram", "own exact %_fixture", false, 200).unwrap();
    store.add("claude", None, "claude", "own other fixture", true, 201).unwrap();
    store.add("telegram", None, "telegram", "own exact %_fixture", false, 99).unwrap();
    store.add("telegram", None, "telegram", "unrelated text", false, 200).unwrap();
    store.add("browser", Some("telegram"), "telegram", "own exact %_fixture", false, 200).unwrap();
    store.add_stats(123, "telegram", 7, 5).unwrap();
    let stats_before = store.stats(0, 1_000).unwrap();
    let inspected = store.exact_texts_since(100, &[("telegram", "own exact %_fixture"), ("claude", "own other fixture")]).unwrap();
    assert_eq!(inspected.records.len(), 2);
    assert_eq!(store.delete_exact_texts(inspected.generation, &inspected.records).unwrap(), 2);
    assert_eq!(store.generation().unwrap().value(), inspected.generation.value() + 1);
    let remaining = store.texts(100).unwrap().records;
    assert_eq!(remaining.len(), 3);
    assert!(remaining.iter().any(|record| record.text == "unrelated text"));
    assert!(remaining.iter().any(|record| record.created == 99));
    assert!(remaining.iter().any(|record| record.scope == "telegram" && record.created == 200 && record.text == "own exact %_fixture"));
    assert!(store.exact_texts_since(100, &[("telegram", "own exact %_fixture"), ("claude", "own other fixture")]).unwrap().records.is_empty());
    assert_eq!(store.stats(0, 1_000).unwrap(), stats_before);
}

#[test]
fn exact_deletion_rejects_stale_generation_and_rolls_back_a_changed_later_tuple() {
    let dir = TempDir::new();
    let store = ready(Store::open(&dir.db(), &key(12)).unwrap());
    store.add("telegram", None, "telegram", "fixture A", false, 200).unwrap();
    store.add("claude", None, "claude", "fixture B", true, 201).unwrap();
    let inspected = store.exact_texts_since(100, &[("telegram", "fixture A"), ("claude", "fixture B")]).unwrap();
    store.delete_scope("absent").unwrap();
    assert!(matches!(store.delete_exact_texts(inspected.generation, &inspected.records), Err(StoreError::Conflict(_))));
    let current = store.generation().unwrap();
    let mut changed = inspected.records.clone();
    changed[1].accepted = !changed[1].accepted;
    assert!(matches!(store.delete_exact_texts(current, &changed), Err(StoreError::Conflict(_))));
    assert_eq!(store.texts(100).unwrap().records.len(), 2, "the earlier matching deletion must roll back");
    assert_eq!(store.generation().unwrap(), current);
}

#[test]
fn exact_deletion_rejects_duplicate_rows_and_duplicate_selection_without_partial_changes() {
    let dir = TempDir::new();
    let store = ready(Store::open(&dir.db(), &key(13)).unwrap());
    store.add("telegram", None, "telegram", "fixture A", false, 200).unwrap();
    store.add("claude", None, "claude", "fixture B", true, 201).unwrap();
    let inspected = store.exact_texts_since(100, &[("telegram", "fixture A"), ("claude", "fixture B")]).unwrap();
    let generation = inspected.generation;
    let one = inspected.records[0].clone();
    assert!(matches!(store.delete_exact_texts(generation, &[one.clone(), one]), Err(StoreError::Conflict(_))));
    assert_eq!(store.texts(100).unwrap().records.len(), 2);
    store.add("claude", None, "claude", "fixture B", true, 201).unwrap();
    assert!(matches!(store.delete_exact_texts(generation, &inspected.records), Err(StoreError::Conflict(_))));
    assert_eq!(store.texts(100).unwrap().records.len(), 3);
    assert_eq!(store.generation().unwrap(), generation);
    assert_eq!(store.delete_exact_texts(generation, &[]).unwrap(), 0);
    assert_eq!(store.generation().unwrap(), generation);
}

/// A fresh directory under the system temp directory, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("writepilot-store-test-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn db(&self) -> PathBuf {
        self.0.join("test.db")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn key(byte: u8) -> Key {
    Key::from_bytes([byte; KEY_LEN])
}

fn ready(opened: Opened) -> Store {
    match opened {
        Opened::Ready(store) => store,
        Opened::Unavailable(u) => panic!("store unavailable: {:?}", u.reason()),
    }
}

fn unavailable(opened: Opened) -> Unavailable {
    match opened {
        Opened::Ready(_) => panic!("store opened although it should not"),
        Opened::Unavailable(u) => u,
    }
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|w| w == needle.as_bytes())
}

/// Every page of the database as SQLCipher decrypts it, freelist pages included.
fn decrypted_pages(store: &Store) -> Vec<u8> {
    let mut stmt = store
        .connection
        .prepare("SELECT data FROM sqlite_dbpage ORDER BY pgno")
        .unwrap();
    let mut pages = Vec::new();
    while stmt.step().unwrap() == Step::Row {
        pages.extend(stmt.column_blob(0));
    }
    assert!(!pages.is_empty());
    pages
}

fn side(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

const MARKER: &str = "MARKER-7f3a9c-the-quick-brown-fox-jumps";
const OTHER: &str = "OTHER-41d2e8-lorem-ipsum-dolor-sit-amet";

#[test]
fn file_is_ciphertext_and_needs_its_key() {
    let dir = TempDir::new();
    let path = dir.db();
    {
        let store = ready(Store::open(&path, &key(1)).unwrap());
        for i in 0..50 {
            store
                .add(
                    "notepad.exe",
                    None,
                    "notepad.exe",
                    &format!("{MARKER} {i}"),
                    true,
                    1_700_000_000 + i,
                )
                .unwrap();
        }
    }
    let raw = fs::read(&path).unwrap();
    assert!(raw.len() >= 4096);
    assert_ne!(&raw[..16], b"SQLite format 3\0");
    assert!(!contains(&raw, MARKER));
    assert!(!contains(&raw, "notepad.exe"));

    // Another key: unavailable, and the file is left exactly as it was.
    let u = unavailable(Store::open(&path, &key(2)).unwrap());
    assert_eq!(u.reason(), UnavailableReason::KeyRejected);
    drop(u);
    assert_eq!(fs::read(&path).unwrap(), raw);

    // No key at all: plain SQLite does not see a database.
    let plain = Connection::open(&path, OpenMode::Existing).unwrap();
    match plain.exec("SELECT count(*) FROM sqlite_master;") {
        Err(StoreError::Sqlite { code, .. }) => assert_eq!(code & 0xff, SQLITE_NOTADB),
        other => panic!("read without a key: {other:?}"),
    }
    drop(plain);

    let store = ready(Store::open(&path, &key(1)).unwrap());
    let texts = store.texts(1).unwrap();
    assert_eq!(
        texts.records,
        vec![Recorded {
            scope: "notepad.exe".into(),
            text: format!("{MARKER} 49"),
            accepted: true,
            created: 1_700_000_049
        }]
    );
    assert_eq!(
        store.counts().unwrap(),
        vec![("notepad.exe".to_string(), 50)]
    );
}

#[test]
fn rollback_journal_is_ciphertext() {
    let dir = TempDir::new();
    let path = dir.db();
    let store = ready(Store::open(&path, &key(1)).unwrap());
    for i in 0..20 {
        store
            .add(
                "app.exe",
                None,
                "app.exe",
                &format!("{MARKER} {i}"),
                false,
                i,
            )
            .unwrap();
    }
    // Inside an open write transaction the journal holds the original pages, marker text among them.
    store
        .connection
        .exec("BEGIN IMMEDIATE; DELETE FROM records;")
        .unwrap();
    let journal = fs::read(side(&path, "-journal")).unwrap();
    assert!(journal.len() >= 4096);
    assert!(!contains(&journal, MARKER));
    store.connection.exec("ROLLBACK;").unwrap();
    assert_eq!(store.counts().unwrap(), vec![("app.exe".to_string(), 20)]);
    // journal_mode=DELETE: no journal outside a transaction.
    assert!(!side(&path, "-journal").exists());
}

#[test]
fn delete_all_erases_records_and_starts_a_new_generation() {
    let dir = TempDir::new();
    let path = dir.db();
    let store = ready(Store::open(&path, &key(3)).unwrap());
    for i in 0..30 {
        store
            .add(
                "chrome.exe",
                Some("mail.example.com"),
                "mail.example.com",
                &format!("{MARKER} {i}"),
                true,
                i,
            )
            .unwrap();
        store
            .add(
                "word.exe",
                None,
                "word.exe",
                &format!("{OTHER} {i}"),
                false,
                i,
            )
            .unwrap();
    }
    store.delete_scope("nothing.exe").unwrap();
    let generation = store.texts(10).unwrap().generation;
    assert_eq!(generation, Generation(1));
    assert!(contains(&decrypted_pages(&store), MARKER));
    // A journal beside the database goes with it.
    fs::write(side(&path, "-journal"), b"stale").unwrap();

    let store = store.delete_all(key(30)).unwrap();

    // The new database continues the generation: texts read before are outdated.
    assert_eq!(store.generation().unwrap(), Generation(2));
    assert_eq!(store.counts().unwrap(), Vec::<(String, u64)>::new());
    assert_eq!(store.texts(10).unwrap().records, Vec::new());
    let pages = decrypted_pages(&store);
    assert!(!contains(&pages, MARKER));
    assert!(!contains(&pages, OTHER));
    assert!(!side(&path, "-journal").exists());
    store
        .add("word.exe", None, "word.exe", "after", true, 5)
        .unwrap();
    drop(store);

    // The old key reads nothing any more; the new one reads the new database.
    assert_eq!(
        unavailable(Store::open(&path, &key(3)).unwrap()).reason(),
        UnavailableReason::KeyRejected
    );
    let store = ready(Store::open(&path, &key(30)).unwrap());
    assert_eq!(store.counts().unwrap(), vec![("word.exe".to_string(), 1)]);
    assert_eq!(store.generation().unwrap(), Generation(2));
}

#[test]
fn delete_scope_keeps_other_scopes_and_starts_a_new_generation() {
    let dir = TempDir::new();
    let store = ready(Store::open(&dir.db(), &key(4)).unwrap());
    store
        .add("a.exe", None, "a.exe", &format!("{MARKER} 1"), true, 10)
        .unwrap();
    store
        .add("a.exe", None, "a.exe", &format!("{MARKER} 2"), false, 11)
        .unwrap();
    store
        .add(
            "chrome.exe",
            Some("site.com"),
            "site.com",
            "from the site",
            true,
            12,
        )
        .unwrap();
    store
        .add("b.exe", None, "b.exe", "from b", true, 13)
        .unwrap();
    assert_eq!(
        store.counts().unwrap(),
        vec![
            ("a.exe".to_string(), 2),
            ("b.exe".to_string(), 1),
            ("site.com".to_string(), 1)
        ]
    );
    let generation = store.texts(100).unwrap().generation;

    assert_eq!(store.delete_scope("a.exe").unwrap(), 2);

    assert_eq!(
        store.counts().unwrap(),
        vec![("b.exe".to_string(), 1), ("site.com".to_string(), 1)]
    );
    assert_ne!(store.generation().unwrap(), generation);
    let texts: Vec<String> = store
        .texts(100)
        .unwrap()
        .records
        .into_iter()
        .map(|r| r.text)
        .collect();
    assert_eq!(
        texts,
        vec!["from b".to_string(), "from the site".to_string()]
    );
    // secure_delete: the freed cells are zeroed, not just unlinked.
    assert!(!contains(&decrypted_pages(&store), MARKER));
    assert_eq!(store.delete_scope("nothing.exe").unwrap(), 0);
}

#[test]
fn texts_read_before_a_deletion_are_of_an_old_generation() {
    let dir = TempDir::new();
    let store = ready(Store::open(&dir.db(), &key(5)).unwrap());
    store.add("a.exe", None, "a.exe", "one", true, 1).unwrap();
    store.add("b.exe", None, "b.exe", "two", true, 2).unwrap();
    let before = store.texts(10).unwrap().generation;
    assert_eq!(store.generation().unwrap(), before);
    store.delete_scope("a.exe").unwrap();
    assert_ne!(store.generation().unwrap(), before);

    let after = store.texts(10).unwrap().generation;
    assert_ne!(after, before);
    assert_eq!(store.generation().unwrap(), after);
    let store = store.delete_all(key(50)).unwrap();
    assert_ne!(store.generation().unwrap(), after);

    // A new record is not a deletion: texts read before it stay current.
    let current = store.texts(10).unwrap().generation;
    store.add("c.exe", None, "c.exe", "three", true, 3).unwrap();
    assert_eq!(store.generation().unwrap(), current);
}

#[test]
fn texts_are_freshest_first_and_limited() {
    let dir = TempDir::new();
    let path = dir.db();
    {
        let store = ready(Store::open(&path, &key(6)).unwrap());
        store
            .add("a.exe", None, "a.exe", "old", false, 100)
            .unwrap();
        store
            .add("chrome.exe", Some("x.org"), "x.org", "new", true, 300)
            .unwrap();
        store
            .add(
                "a.exe",
                None,
                "a.exe",
                "middle\0with nul and ünïcode",
                true,
                200,
            )
            .unwrap();
        store
            .add("a.exe", None, "a.exe", "same second, later row", false, 300)
            .unwrap();
    }
    // Reopened with its key: everything is still there.
    let store = ready(Store::open(&path, &key(6)).unwrap());
    let texts = store.texts(3).unwrap().records;
    assert_eq!(
        texts,
        vec![
            Recorded {
                scope: "a.exe".into(),
                text: "same second, later row".into(),
                accepted: false,
                created: 300
            },
            Recorded {
                scope: "x.org".into(),
                text: "new".into(),
                accepted: true,
                created: 300
            },
            Recorded {
                scope: "a.exe".into(),
                text: "middle\0with nul and ünïcode".into(),
                accepted: true,
                created: 200
            },
        ]
    );
}

#[test]
fn delete_all_from_unavailable_starts_a_new_database() {
    let dir = TempDir::new();
    let path = dir.db();
    {
        let store = ready(Store::open(&path, &key(7)).unwrap());
        store.add("a.exe", None, "a.exe", MARKER, true, 1).unwrap();
    }
    let database = fs::read(&path).unwrap();
    let u = unavailable(Store::open(&path, &key(8)).unwrap());
    assert_eq!(fs::read(&path).unwrap(), database);
    // A journal beside the database goes with it.
    fs::write(side(&path, "-journal"), b"stale").unwrap();

    let store = u.delete_all(key(8)).unwrap();
    assert!(!side(&path, "-journal").exists());
    assert_eq!(store.counts().unwrap(), Vec::<(String, u64)>::new());
    store.add("b.exe", None, "b.exe", "fresh", true, 2).unwrap();
    drop(store);

    assert_eq!(
        unavailable(Store::open(&path, &key(7)).unwrap()).reason(),
        UnavailableReason::KeyRejected
    );
    let store = ready(Store::open(&path, &key(8)).unwrap());
    assert_eq!(store.counts().unwrap(), vec![("b.exe".to_string(), 1)]);
}

#[test]
fn a_journal_left_without_its_database_is_not_rolled_in() {
    let dir = TempDir::new();
    let path = dir.db();
    fs::write(side(&path, "-journal"), b"left over").unwrap();
    let store = ready(Store::open(&path, &key(9)).unwrap());
    assert!(!side(&path, "-journal").exists());
    assert_eq!(store.counts().unwrap(), Vec::<(String, u64)>::new());
}

#[test]
fn a_file_that_is_not_ours_is_rejected_not_replaced() {
    let dir = TempDir::new();
    let path = dir.db();
    fs::write(&path, vec![0x5a; 8192]).unwrap();
    assert_eq!(
        unavailable(Store::open(&path, &key(10)).unwrap()).reason(),
        UnavailableReason::KeyRejected
    );
    assert_eq!(fs::read(&path).unwrap(), vec![0x5a; 8192]);
}

#[test]
fn the_key_does_not_pass_through_sql() {
    let dir = TempDir::new();
    let connection = Connection::open(&dir.db(), OpenMode::Create).unwrap();
    let mut statements = Vec::new();
    connection.trace(&mut statements);
    apply_key(&connection, &key(0xab)).unwrap();
    connection.untrace();
    assert_eq!(
        statements,
        vec!["SELECT count(*) FROM sqlite_master;".to_string()]
    );
}

/// The SQLCipher extra-init hook must finish before *any* first connection is keyed. A fresh child process is
/// necessary: another store test would otherwise initialize the library before this race can be exercised.
#[test]
fn first_parallel_opens_wait_for_sqlcipher_initialization() {
    const CHILD: &str = "WRITEPILOT_STORE_FIRST_OPEN_CHILD";
    if std::env::var_os(CHILD).is_none() {
        for round in 0..12 {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::first_parallel_opens_wait_for_sqlcipher_initialization",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "cold-start round {round}:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        return;
    }
    let start = std::sync::Barrier::new(32);
    std::thread::scope(|scope| {
        let jobs: Vec<_> = (0..32)
            .map(|i| {
                let start = &start;
                scope.spawn(move || {
                    start.wait();
                    let db = Connection::open(Path::new(":memory:"), OpenMode::Create).unwrap();
                    apply_key(&db, &key(i + 1)).unwrap();
                    db.exec("CREATE TABLE own(value); INSERT INTO own VALUES(42);")
                        .unwrap();
                    let mut row = db.prepare("SELECT value FROM own").unwrap();
                    assert_eq!(row.step().unwrap(), Step::Row);
                    assert_eq!(row.column_int64(0), 42);
                    assert_eq!(row.step().unwrap(), Step::Done);
                })
            })
            .collect();
        for job in jobs {
            job.join().unwrap();
        }
    });
}

/// Opens `path` as unavailable and checks that the file is left as it was.
fn unavailable_untouched(path: &Path, key_byte: u8) -> UnavailableReason {
    let before = fs::read(path).unwrap();
    let reason = unavailable(Store::open(path, &key(key_byte)).unwrap()).reason();
    assert_eq!(fs::read(path).unwrap(), before);
    reason
}

#[test]
fn an_empty_file_from_an_interrupted_creation_is_damaged_and_can_be_deleted() {
    let dir = TempDir::new();
    let path = dir.db();
    fs::write(&path, b"").unwrap();
    assert_eq!(unavailable_untouched(&path, 11), UnavailableReason::Damaged);
    // Asked again, the same answer: not an error on every open.
    let u = unavailable(Store::open(&path, &key(11)).unwrap());
    assert_eq!(u.reason(), UnavailableReason::Damaged);
    let store = u.delete_all(key(11)).unwrap();
    store.add("a.exe", None, "a.exe", "fresh", true, 1).unwrap();
    drop(store);
    assert_eq!(
        ready(Store::open(&path, &key(11)).unwrap())
            .counts()
            .unwrap(),
        vec![("a.exe".to_string(), 1)]
    );
}

#[test]
fn a_database_without_meta_is_damaged() {
    let dir = TempDir::new();
    let path = dir.db();
    {
        let connection = Connection::open(&path, OpenMode::Create).unwrap();
        apply_key(&connection, &key(12)).unwrap();
        connection
            .exec("CREATE TABLE other(x); INSERT INTO other VALUES(1);")
            .unwrap();
    }
    assert_eq!(unavailable_untouched(&path, 12), UnavailableReason::Damaged);
}

#[test]
fn an_unknown_schema_version_is_damaged() {
    let dir = TempDir::new();
    let path = dir.db();
    {
        let store = ready(Store::open(&path, &key(13)).unwrap());
        store.add("a.exe", None, "a.exe", "one", true, 1).unwrap();
        store
            .connection
            .exec("UPDATE meta SET value = 99 WHERE key = 'schema';")
            .unwrap();
    }
    assert_eq!(unavailable_untouched(&path, 13), UnavailableReason::Damaged);
}

fn filled(path: &Path, key_byte: u8) {
    let store = ready(Store::open(path, &key(key_byte)).unwrap());
    for i in 0..300 {
        store
            .add("a.exe", None, "a.exe", &format!("{MARKER} {i}"), true, i)
            .unwrap();
    }
}

#[test]
fn a_truncated_database_is_damaged() {
    let dir = TempDir::new();
    let path = dir.db();
    filled(&path, 14);
    let raw = fs::read(&path).unwrap();
    assert!(raw.len() > 3 * 4096);
    // Page 1 stays whole; the next page is cut in half.
    fs::write(&path, &raw[..4096 + 2048]).unwrap();
    assert_eq!(unavailable_untouched(&path, 14), UnavailableReason::Damaged);
}

#[test]
fn a_damaged_page_with_the_right_key_is_damaged() {
    let dir = TempDir::new();
    let path = dir.db();
    filled(&path, 15);
    let mut raw = fs::read(&path).unwrap();
    // A byte inside the second page: its HMAC no longer matches.
    raw[4096 + 100] ^= 0x01;
    fs::write(&path, &raw).unwrap();
    assert_eq!(unavailable_untouched(&path, 15), UnavailableReason::Damaged);
}

#[cfg(windows)]
mod protected {
    use super::*;

    #[test]
    fn creates_a_pair_and_reopens_it() {
        let dir = TempDir::new();
        let data = dir.0.join("data");
        {
            let store = ready(Store::open_protected(&data).unwrap());
            store
                .add("notepad.exe", None, "notepad.exe", MARKER, true, 1)
                .unwrap();
        }
        let blob = fs::read(data.join(KEY_FILE)).unwrap();
        assert!(blob.len() > KEY_LEN);
        assert!(!contains(
            &fs::read(data.join(DATABASE_FILE)).unwrap(),
            MARKER
        ));

        let store = ready(Store::open_protected(&data).unwrap());
        assert_eq!(
            store.counts().unwrap(),
            vec![("notepad.exe".to_string(), 1)]
        );
        // Reopening does not rewrite the key.
        assert_eq!(fs::read(data.join(KEY_FILE)).unwrap(), blob);
    }

    #[test]
    fn a_damaged_key_file_is_unavailable_and_nothing_is_touched() {
        let dir = TempDir::new();
        let data = dir.0.join("data");
        {
            let store = ready(Store::open_protected(&data).unwrap());
            store
                .add("notepad.exe", None, "notepad.exe", MARKER, true, 1)
                .unwrap();
        }
        let mut blob = fs::read(data.join(KEY_FILE)).unwrap();
        let middle = blob.len() / 2;
        blob[middle] ^= 0x01;
        fs::write(data.join(KEY_FILE), &blob).unwrap();
        let database = fs::read(data.join(DATABASE_FILE)).unwrap();

        let u = unavailable(Store::open_protected(&data).unwrap());
        assert!(
            matches!(u.reason(), UnavailableReason::KeyUnreadable(code) if code != 0),
            "{:?}",
            u.reason()
        );
        drop(u);
        assert_eq!(fs::read(data.join(KEY_FILE)).unwrap(), blob);
        assert_eq!(fs::read(data.join(DATABASE_FILE)).unwrap(), database);
        // Asked again, the same answer: no new pair was made in the meantime.
        assert!(matches!(
            unavailable(Store::open_protected(&data).unwrap()).reason(),
            UnavailableReason::KeyUnreadable(_)
        ));
    }

    #[test]
    fn delete_all_from_unavailable_makes_a_working_pair() {
        let dir = TempDir::new();
        let data = dir.0.join("data");
        {
            let store = ready(Store::open_protected(&data).unwrap());
            store
                .add("notepad.exe", None, "notepad.exe", MARKER, true, 1)
                .unwrap();
        }
        let old_blob = fs::read(data.join(KEY_FILE)).unwrap();
        let mut blob = old_blob.clone();
        blob[0] ^= 0xff;
        fs::write(data.join(KEY_FILE), &blob).unwrap();

        let u = unavailable(Store::open_protected(&data).unwrap());
        let store = u.delete_all(Key::generate().unwrap()).unwrap();
        assert_eq!(store.counts().unwrap(), Vec::<(String, u64)>::new());
        store
            .add("word.exe", None, "word.exe", "fresh", true, 2)
            .unwrap();
        drop(store);

        let new_blob = fs::read(data.join(KEY_FILE)).unwrap();
        assert_ne!(new_blob, blob);
        assert_ne!(new_blob, old_blob);
        let store = ready(Store::open_protected(&data).unwrap());
        assert_eq!(store.counts().unwrap(), vec![("word.exe".to_string(), 1)]);
    }

    #[test]
    fn delete_all_on_a_ready_store_replaces_the_key() {
        let dir = TempDir::new();
        let data = dir.0.join("data");
        let store = ready(Store::open_protected(&data).unwrap());
        store
            .add("notepad.exe", None, "notepad.exe", MARKER, true, 1)
            .unwrap();
        let old_blob = fs::read(data.join(KEY_FILE)).unwrap();
        let old_key = dpapi::unprotect_key(&old_blob).unwrap();

        let store = store.delete_all(Key::generate().unwrap()).unwrap();
        assert_eq!(store.generation().unwrap(), Generation(1));
        store
            .add("word.exe", None, "word.exe", "fresh", true, 2)
            .unwrap();
        drop(store);

        assert_ne!(fs::read(data.join(KEY_FILE)).unwrap(), old_blob);
        assert_eq!(
            unavailable(Store::open(&data.join(DATABASE_FILE), &old_key).unwrap()).reason(),
            UnavailableReason::KeyRejected
        );
        let store = ready(Store::open_protected(&data).unwrap());
        assert_eq!(store.counts().unwrap(), vec![("word.exe".to_string(), 1)]);
    }

    #[test]
    fn a_missing_key_file_is_unavailable() {
        let dir = TempDir::new();
        let data = dir.0.join("data");
        drop(ready(Store::open_protected(&data).unwrap()));
        fs::remove_file(data.join(KEY_FILE)).unwrap();
        assert_eq!(
            unavailable(Store::open_protected(&data).unwrap()).reason(),
            UnavailableReason::KeyMissing
        );
        assert!(data.join(DATABASE_FILE).exists());
        assert!(!data.join(KEY_FILE).exists());
    }
}

#[test]
fn statistics_add_up_per_day_and_place_and_are_read_by_period() {
    let dir = TempDir::new();
    let store = ready(Store::open(&dir.db(), &key(1)).unwrap());
    store.add_stats(20_000, "notepad.exe", 3, 0).unwrap();
    store.add_stats(20_000, "notepad.exe", 2, 5).unwrap();
    store.add_stats(20_000, "mail.example.com", 1, 0).unwrap();
    store.add_stats(20_002, "notepad.exe", 7, 0).unwrap();
    let rows = store.stats(20_000, 20_001).unwrap();
    assert_eq!(
        rows,
        vec![
            DayCount {
                day: 20_000,
                place: "mail.example.com".into(),
                completed: 1,
                rewritten: 0
            },
            DayCount {
                day: 20_000,
                place: "notepad.exe".into(),
                completed: 5,
                rewritten: 5
            },
        ]
    );
    drop(store);
    let reopened = ready(Store::open(&dir.db(), &key(1)).unwrap());
    assert_eq!(
        reopened.stats(20_002, 20_002).unwrap()[0].completed,
        7,
        "counters survive reopening"
    );
}

#[test]
fn a_database_made_before_statistics_gets_the_table_on_open() {
    let dir = TempDir::new();
    let store = ready(Store::open(&dir.db(), &key(1)).unwrap());
    store
        .add(
            "notepad.exe",
            None,
            "notepad.exe",
            "some recorded text here",
            true,
            1,
        )
        .unwrap();
    store.connection.exec("DROP TABLE stats;").unwrap();
    drop(store);
    let reopened = ready(Store::open(&dir.db(), &key(1)).unwrap());
    reopened.add_stats(1, "notepad.exe", 1, 0).unwrap();
    assert_eq!(reopened.stats(0, 10).unwrap().len(), 1);
    assert_eq!(
        reopened.texts(10).unwrap().records.len(),
        1,
        "the records stay"
    );
}
