//! End to end: the recorder and the secret filter of the core write into a real encrypted database, and deletions
//! reach the profile in the field the caret is in.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use writepilot_core::personal::profile::Writing;
use writepilot_core::personal::record::{Recorder, Sample};
use writepilot_core::personal::samples::{PROSE, assert_gone, corpus, phrases};
use writepilot_core::prompt::SuggestPrompt;
use writepilot_core::suggest::{Effect, Field, Settings, Suggester};
use writepilot_store::{KEY_LEN, Key, Opened, Store, Texts, UnavailableReason};

const OLD_KEY: [u8; KEY_LEN] = [7; KEY_LEN];
const NEW_KEY: [u8; KEY_LEN] = [8; KEY_LEN];

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("writepilot-store-e2e-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    /// Every byte of every file in the directory (the database and anything SQLite keeps next to it).
    fn raw(&self) -> String {
        let mut all = Vec::new();
        for entry in fs::read_dir(&self.0).unwrap() {
            all.extend(fs::read(entry.unwrap().path()).unwrap());
        }
        String::from_utf8_lossy(&all).into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open(dir: &TempDir) -> Store {
    match Store::open(&dir.0.join("test.db"), &Key::from_bytes(OLD_KEY)).unwrap() {
        Opened::Ready(store) => store,
        Opened::Unavailable(u) => panic!("store unavailable: {:?}", u.reason()),
    }
}

/// Recording on, every text («Record text even when you accept no suggestion»).
fn everything() -> Settings {
    Settings { record: true, record_unaccepted: true, ..Settings::default() }
}

/// One visit of a field: the snapshot, then focus leaves. Returns what the recorder gives.
fn visit(r: &mut Recorder, field: &Field, settings: &Settings) -> Option<Sample> {
    assert_eq!(r.on_field(field, settings), None);
    r.on_focus_lost(settings)
}

fn store_sample(store: &Store, s: &Sample, at: i64) {
    store.add(&s.app, s.domain.as_deref(), &s.scope, &s.text, s.accepted, at).unwrap();
}

fn writing(texts: &Texts) -> Vec<Writing> {
    texts.records.iter().map(|r| Writing { scope: r.scope.clone(), text: r.text.clone(), created: r.created }).collect()
}

fn last_request(fx: &[Effect]) -> (u64, SuggestPrompt) {
    match fx.last() {
        Some(Effect::Request { ticket, prompt, .. }) => (*ticket, prompt.clone()),
        other => panic!("a request was expected, got {other:?}"),
    }
}

#[test]
fn secrets_short_texts_and_closed_fields_never_reach_the_database() {
    let dir = TempDir::new();
    let store = open(&dir);
    let settings = everything();
    let mut r = Recorder::new();
    let mut element = 0;
    let mut at = 0;
    let mut texts: Vec<(String, String)> = Vec::new(); // (what, secret part)
    for (what, secret, core, _) in corpus() {
        for text in phrases(secret) {
            element += 1;
            at += 1;
            let s = visit(&mut r, &Field::text("Outlook.exe", element, &text, ""), &settings)
                .unwrap_or_else(|| panic!("{what}: the rest of the phrase is recorded"));
            store_sample(&store, &s, at);
            texts.push((what.to_string(), core.to_string()));
        }
    }
    for (text, password) in PROSE {
        element += 1;
        at += 1;
        let s = visit(&mut r, &Field::text("Outlook.exe", element, text, ""), &settings).expect("recorded");
        store_sample(&store, &s, at);
        texts.push((text.to_string(), password.to_string()));
    }
    // never recorded: a short text, a password field, a search field (each in its own app, so counts show them)
    let long = "Это длинный обычный текст, который в другом поле записался бы без вопросов.";
    let closed = [
        Field::text("notes.exe", 1, "Ок, договорились на завтра", ""),
        Field { password: true, ..Field::text("bank.exe", 1, long, "") },
        Field { search: true, ..Field::text("explorer.exe", 1, long, "") },
    ];
    for f in &closed {
        if let Some(s) = visit(&mut r, f, &settings) {
            store_sample(&store, &s, 1000);
        }
    }

    assert_eq!(store.counts().unwrap(), vec![("outlook".to_string(), 49)]);
    let stored = store.texts(1000).unwrap().records;
    assert_eq!(stored.len(), 49);
    let all: String = stored.iter().map(|x| x.text.as_str()).collect::<Vec<_>>().join("\n");
    // the rest of the phrases is there: the check below looks at real records
    assert_eq!(all.matches("только никому не показывай").count(), 20);
    assert_eq!(all.matches("Please store it somewhere safe today.").count(), 20);
    for (what, secret) in &texts {
        assert_gone(&all, secret, what);
    }
    assert!(!all.contains("Это длинный обычный текст"));
    drop(store);
    // on disk there is no open text at all: the file is SQLCipher pages
    let raw = dir.raw();
    assert!(!raw.contains("только никому не показывай") && !raw.contains("Please store it somewhere safe"));
    assert!(!raw.contains("SQLite format 3"), "the header is encrypted too");
}

const MAIL: &str = "Добрый день, коллеги! Прошу согласовать бюджет отдела до конца пятницы.";
const CHAT: &str = "Короче, завтра созвонимся и всё обсудим по проекту, захвати ноутбук.";

/// A store with one text of Outlook and one of Telegram, recorded through the recorder.
fn two_scopes(dir: &TempDir) -> Store {
    let store = open(dir);
    let settings = everything();
    let mut r = Recorder::new();
    for (i, (app, text)) in [("Outlook.exe", MAIL), ("Telegram.exe", CHAT)].into_iter().enumerate() {
        let s = visit(&mut r, &Field::text(app, 1, text, ""), &settings).expect("recorded");
        store_sample(&store, &s, i as i64 + 1);
    }
    store
}

/// The suggester with the stored texts, in an Outlook field: returns it, the request made and its prompt.
fn suggester_in_outlook(store: &Store) -> (Suggester, Texts, u64, SuggestPrompt) {
    let texts = store.texts(500).unwrap();
    assert_eq!(texts.generation, store.generation().unwrap(), "fresh texts are of the current generation");
    let mut s = Suggester::new(Settings::default());
    s.set_writing(writing(&texts), texts.generation.value());
    let fx = s.on_field(Field::text("Outlook.exe", 9, "Добрый день, отправляю отчёт", ""), 1000);
    let (ticket, prompt) = last_request(&fx);
    (s, texts, ticket, prompt)
}

#[test]
fn delete_all_reaches_the_database_the_old_reads_and_the_current_field() {
    let dir = TempDir::new();
    let store = two_scopes(&dir);
    let (mut s, before, old, prompt) = suggester_in_outlook(&store);
    assert!(prompt.stable.contains(MAIL) && prompt.stable.contains(CHAT), "{}", prompt.stable);

    let store = store.delete_all(Key::from_bytes(NEW_KEY)).unwrap();

    let after = store.texts(500).unwrap();
    assert!(after.records.is_empty());
    assert_ne!(before.generation, store.generation().unwrap(), "texts read before the deletion are outdated");
    assert_eq!(after.generation, store.generation().unwrap());
    let fx = s.delete_writing(writing(&after), after.generation.value(), 2000);
    assert!(fx.contains(&Effect::Cancel { ticket: old }), "the request with the old profile is cancelled: {fx:?}");
    let (_, prompt) = last_request(&fx);
    assert_eq!(prompt.stable, "", "no profile is left in the current field");
    // the outdated read finishing late does not bring the texts back into the next field
    s.set_writing(writing(&before), before.generation.value());
    let fx = s.on_field(Field::text("Outlook.exe", 10, "Добрый день, ещё одно письмо", ""), 3000);
    assert!(!last_request(&fx).1.stable.contains(MAIL));
    // the new database is under the new key only
    let path = store.path().to_path_buf();
    drop(store);
    match Store::open(&path, &Key::from_bytes(OLD_KEY)).unwrap() {
        Opened::Unavailable(u) => assert_eq!(u.reason(), UnavailableReason::KeyRejected),
        Opened::Ready(_) => panic!("the old key opens the database made by Delete All"),
    }
    match Store::open(&path, &Key::from_bytes(NEW_KEY)).unwrap() {
        Opened::Ready(store) => assert!(store.texts(500).unwrap().records.is_empty()),
        Opened::Unavailable(u) => panic!("the new key does not open it: {:?}", u.reason()),
    }
}

#[test]
fn delete_scope_leaves_the_other_scopes_in_the_rebuilt_profile() {
    let dir = TempDir::new();
    let store = two_scopes(&dir);
    let (mut s, before, old, prompt) = suggester_in_outlook(&store);
    assert!(prompt.stable.find(MAIL).unwrap() < prompt.stable.find(CHAT).unwrap(), "the current app first");

    assert_eq!(store.delete_scope("outlook").unwrap(), 1);

    assert_eq!(store.counts().unwrap(), vec![("telegram".to_string(), 1)]);
    assert_ne!(before.generation, store.generation().unwrap());
    let after = store.texts(500).unwrap();
    assert_eq!(after.records.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(), [CHAT]);
    let fx = s.delete_writing(writing(&after), after.generation.value(), 2000);
    assert!(fx.contains(&Effect::Cancel { ticket: old }));
    let (_, prompt) = last_request(&fx);
    assert!(!prompt.stable.contains(MAIL), "{}", prompt.stable);
    assert!(prompt.stable.contains(CHAT), "{}", prompt.stable);
}
