//! Remove only a reviewed, finite set of test samples recorded on a working desktop.
//! Inspect first; no recorded text or DPAPI/key material is printed or saved.
//!
//! test_records_cleanup --desktop-test 1 --mode inspect --since 1794795488
//!   --data-dir <existing app data directory> --plan <private dir>/test-records-cleanup-plan.json
//! test_records_cleanup --desktop-test 1 --mode apply --since 1794795488
//!   --data-dir <same directory> --plan <same file> --generation <inspect value> --ids <numeric IDs>

use std::{collections::{BTreeMap, BTreeSet}, fmt::Write as _, path::PathBuf};
use writepilot_store::{Generation, Recorded, Store, StoreError};

const EARLIEST_TEST: i64 = 1_794_795_488;
const ID_RADIX: u64 = 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode { Inspect, Apply }

struct Options {
    mode: Mode,
    since: i64,
    data: PathBuf,
    plan: PathBuf,
    generation: Option<i64>,
    ids: BTreeSet<u64>,
}

struct Case { scope: &'static str, label: String, text: String }
struct Match { id: u64, case: usize, record: Recorded, count: u64 }

fn main() {
    if let Err(error) = run() {
        // All messages are fixed labels/system error codes, never recorded writing or key data.
        eprintln!("test_records_cleanup: {error}");
        std::process::exit(1);
    }
}

fn options(arguments: &[String]) -> Result<Options, &'static str> {
    if arguments.len() % 2 != 0 { return Err("arguments require --key value pairs"); }
    let mut values = BTreeMap::new();
    for pair in arguments.chunks_exact(2) {
        if !matches!(pair[0].as_str(), "--desktop-test" | "--mode" | "--since" | "--data-dir" | "--plan" | "--generation" | "--ids") {
            return Err("unknown argument");
        }
        if values.insert(pair[0].as_str(), pair[1].as_str()).is_some() { return Err("duplicate argument"); }
    }
    if values.get("--desktop-test") != Some(&"1") { return Err("explicit --desktop-test 1 is required"); }
    let mode = match values.get("--mode") { Some(&"inspect") => Mode::Inspect, Some(&"apply") => Mode::Apply, _ => return Err("mode must be inspect or apply") };
    let since = values.get("--since").ok_or("--since is required")?.parse::<i64>().map_err(|_| "invalid since")?;
    if since < EARLIEST_TEST { return Err("since precedes the test session"); }
    let data = PathBuf::from(values.get("--data-dir").ok_or("--data-dir is required")?);
    let plan = PathBuf::from(values.get("--plan").ok_or("--plan is required")?);
    if !data.is_absolute() || !plan.is_absolute() { return Err("data and plan paths must be absolute"); }
    if plan.file_name().and_then(|name| name.to_str()) != Some("test-records-cleanup-plan.json") {
        return Err("plan file must be named test-records-cleanup-plan.json");
    }
    let generation = values.get("--generation").map(|value| value.parse::<i64>().map_err(|_| "invalid generation")).transpose()?;
    if generation.is_some_and(|generation| generation < 0) { return Err("invalid generation"); }
    let mut ids = BTreeSet::new();
    if let Some(value) = values.get("--ids") {
        for value in value.split(',') {
            if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) { return Err("ids must be comma-separated positive integers"); }
            let id = value.parse::<u64>().map_err(|_| "invalid id")?;
            if id == 0 || !ids.insert(id) { return Err("ids must be unique positive integers"); }
        }
    }
    match mode {
        Mode::Inspect if generation.is_some() || !ids.is_empty() => return Err("inspect does not accept generation or ids"),
        Mode::Apply if generation.is_none() || ids.is_empty() => return Err("apply requires inspect generation and selected numeric ids"),
        _ => {}
    }
    Ok(Options { mode, since, data, plan, generation, ids })
}

fn catalogue() -> Vec<Case> {
    // Exact typed inputs of the recorded Claude and Telegram test sessions (model, dynamic and tab,
    // visual-line and wrap-tab requests). Claude accepted " in"; no generated Telegram suffix was accepted.
    let typed = [
        ("claude", "claude-base", "I want to create a text rewriting application"),
        ("claude", "claude-dynamic", "I want to create a text rewriting application and"),
        ("claude", "claude-typed-rust", "I want to create a text rewriting application in Rust"),
        ("claude", "claude-accepted-in", "I want to create a text rewriting application in"),
        ("telegram", "telegram-ru-wrap", "Я набираю длинное сообщение и подхожу к правому "),
        ("telegram", "telegram-en-wrap", "I am building an application that helps people write "),
    ];
    let mut exact = BTreeMap::new();
    for (scope, label, text) in typed {
        // This materializes a finite, literal set from our known typed inputs. SQL still uses
        // equality, never LIKE/starts_with against the database. Intermediate UIA snapshots
        // may have recorded one of these prefixes before our own field cleanup.
        for (index, (byte, character)) in text.char_indices().enumerate() {
            let prefix = &text[..byte + character.len_utf8()];
            let length = index + 1;
            if length >= 30 && prefix.split_whitespace().count() >= 6 {
                exact.entry((scope, prefix.to_owned())).or_insert_with(|| format!("{label}-chars-{length}"));
            }
        }
    }
    // Short fixtures cannot normally pass today's recorder minimum; exact legacy matches only.
    for (scope, label, text) in [("claude","claude-many-letters","Many letters"),
        ("telegram","telegram-many-letters","Many letters"),
        ("telegram","telegram-linebreak-base","Много текста здесь: неси лес")] {
        exact.entry((scope,text.to_owned())).or_insert_with(|| label.into());
    }
    exact.into_iter().map(|((scope,text),label)| Case { scope,label,text }).collect()
}

fn store_error(error: StoreError) -> String {
    match error {
        StoreError::Sqlite { code, .. } => format!("sqlite error code {code}"),
        StoreError::Io(error) => format!("file error kind {:?}", error.kind()),
        StoreError::Protect(code) => format!("DPAPI error code {code}"),
        StoreError::Conflict(reason) => format!("snapshot conflict: {reason}"),
        StoreError::Random => "random generator failed".into(),
        StoreError::PathNotUtf8 => "path is not UTF-8".into(),
        StoreError::TooLong => "value is too long".into(),
    }
}

fn inspect(store: &Store, since: i64, cases: &[Case]) -> Result<(Generation, Vec<Match>), String> {
    if cases.len() * 2 >= ID_RADIX as usize { return Err("finite fixture catalogue is too large".into()); }
    let pairs: Vec<_> = cases.iter().map(|case| (case.scope, case.text.as_str())).collect();
    let texts = store.exact_texts_since(since, &pairs).map_err(store_error)?;
    let mut matches: BTreeMap<u64, Match> = BTreeMap::new();
    for record in texts.records {
        if record.created < since || since < EARLIEST_TEST { return Err("candidate timestamp guard failed".into()); }
        let case = cases.iter().position(|case| case.scope == record.scope && case.text == record.text)
            .ok_or("candidate exact fixture guard failed")?;
        if !matches!(record.scope.as_str(), "telegram" | "claude") { return Err("candidate app guard failed".into()); }
        // An injective tuple identifier over this fixed catalogue, timestamp and accepted flag.
        // It is not a database rowid or a hash; duplicate exact tuples remain explicitly counted.
        let id = u64::try_from(record.created).ok().and_then(|created| created.checked_mul(ID_RADIX))
            .and_then(|base| base.checked_add(case as u64 * 2 + u64::from(record.accepted)))
            .ok_or("candidate identifier overflow")?;
        if let Some(previous) = matches.get_mut(&id) {
            if previous.record != record { return Err("candidate identifier conflict".into()); }
            previous.count = previous.count.checked_add(1).ok_or("candidate count overflow")?;
        } else { matches.insert(id, Match { id, case, record, count:1 }); }
    }
    Ok((texts.generation, matches.into_values().collect()))
}

fn plan_json(since: i64, generation: Generation, matches: &[Match], cases: &[Case]) -> String {
    let count: u64 = matches.iter().map(|row| row.count).sum();
    let mut out = format!("{{\n\"version\":1,\"since\":{since},\"generation\":{},\"matches\":{count},\"rows\":[\n", generation.value());
    for (index, row) in matches.iter().enumerate() {
        if index > 0 { out.push_str(",\n"); }
        let app = if cases[row.case].scope == "telegram" { "Telegram.exe" } else { "Claude.exe" };
        write!(out, "{{\"id\":{},\"created\":{},\"app\":\"{app}\",\"accepted\":{},\"match\":\"{}\",\"count\":{}}}",
            row.id,row.record.created,row.record.accepted,cases[row.case].label,row.count).expect("writing metadata to a string");
    }
    out.push_str("\n]}\n");
    out
}

fn selected(options: &Options, generation: Generation, matches: &[Match], cases: &[Case], plan: &str) -> Result<Vec<Recorded>, &'static str> {
    if options.mode != Mode::Apply || options.ids.is_empty() { return Err("explicit apply selection is required"); }
    if options.generation != Some(generation.value()) { return Err("generation changed; inspect again"); }
    // Canonical byte equality verifies the entire metadata plan without parsing arbitrary JSON
    // or persisting recorded bodies. Do not edit/reformat the plan between inspect and apply.
    if plan != plan_json(options.since,generation,matches,cases) { return Err("inspection plan changed; inspect again"); }
    let mut result = Vec::new();
    for id in &options.ids {
        let row = matches.iter().find(|row| row.id == *id).ok_or("selected id is not in the inspection plan")?;
        if row.count != 1 { return Err("selected tuple is ambiguous; no rows deleted"); }
        result.push(row.record.clone());
    }
    Ok(result)
}

#[cfg(not(windows))]
fn run() -> Result<(), String> {
    let _ = options(&std::env::args().skip(1).collect::<Vec<_>>()).map_err(str::to_owned)?;
    Err("test records cleanup requires Windows DPAPI under the owning app user; no database opened".into())
}

#[cfg(windows)]
fn run() -> Result<(), String> {
    use std::{fs::{self, OpenOptions}, io::Write as _};
    use writepilot_store::{DATABASE_FILE, KEY_FILE, Opened};
    let options = options(&std::env::args().skip(1).collect::<Vec<_>>()).map_err(str::to_owned)?;
    let data = fs::canonicalize(&options.data).map_err(|_| "existing app data directory is required")?;
    let plan_parent = fs::canonicalize(options.plan.parent().ok_or("plan parent is required")?)
        .map_err(|_| "existing private plan directory is required")?;
    if plan_parent.starts_with(&data) { return Err("plan must be outside the app data directory".into()); }
    for name in [DATABASE_FILE, KEY_FILE] {
        let metadata = fs::symlink_metadata(data.join(name)).map_err(|_| "existing database and DPAPI blob are required; nothing created")?;
        if !metadata.file_type().is_file() { return Err("database and DPAPI blob must be existing regular files".into()); }
    }
    let plan_before = if options.mode == Mode::Apply {
        let metadata = fs::symlink_metadata(&options.plan).map_err(|_| "reviewed inspection plan is missing")?;
        if !metadata.file_type().is_file() || metadata.len() > 2_000_000 { return Err("inspection plan is not a bounded regular file".into()); }
        Some(fs::read_to_string(&options.plan).map_err(|_| "inspection plan cannot be read")?)
    } else {
        if options.plan.exists() { return Err("inspection plan already exists; use a new private directory".into()); }
        None
    };
    // DPAPI is handled exclusively inside the normal Store API. No direct key/blob read,
    // SQL, sqlite handle access, raw database read, or key output occurs in this example.
    let store = match Store::open_protected(&data).map_err(store_error)? {
        Opened::Ready(store) => store,
        Opened::Unavailable(_) => return Err("store is unavailable; no repair, reset or deletion attempted".into()),
    };
    let cases = catalogue();
    let (generation,matches) = inspect(&store,options.since,&cases)?;
    let plan = plan_json(options.since,generation,&matches,&cases);
    match options.mode {
        Mode::Inspect => {
            let mut file = OpenOptions::new().write(true).create_new(true).open(&options.plan)
                .map_err(|_| "cannot create a new private inspection plan")?;
            file.write_all(plan.as_bytes()).map_err(|_| "cannot write inspection metadata")?;
            file.sync_all().map_err(|_| "cannot flush inspection metadata")?;
            print!("{plan}");
        }
        Mode::Apply => {
            let selected = selected(&options,generation,&matches,&cases,plan_before.as_deref().ok_or("inspection plan required")?).map_err(str::to_owned)?;
            let removed = store.delete_exact_texts(generation,&selected).map_err(store_error)?;
            println!("{{\"applied\":{removed},\"generation_before\":{},\"generation_after\":{}}}",
                generation.value(),store.generation().map_err(store_error)?.value());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args(mode: &str) -> Vec<String> {
        let mut arguments: Vec<String> = ["--desktop-test","1","--mode",mode,"--since","1794795488","--data-dir","",
            "--plan",""].into_iter().map(str::to_owned).collect();
        arguments[7] = std::env::temp_dir().join("test-records-cleanup-fixture-data").to_string_lossy().into_owned();
        arguments[9] = std::env::temp_dir().join("test-records-cleanup-fixture-private").join("test-records-cleanup-plan.json").to_string_lossy().into_owned();
        arguments
    }
    #[test]
    fn fixture_set_is_finite_unicode_safe_and_never_allows_unverified_suffixes() {
        let cases = catalogue();
        let allowed = |scope: &str,text: &str| cases.iter().any(|case| case.scope == scope && case.text == text);
        assert!(allowed("claude","I want to create a text rewriting application in"));
        assert!(allowed("telegram","Я набираю длинное сообщение и подхожу к правому "));
        assert!(allowed("claude","I want to create a text rewriti"));
        assert!(!allowed("telegram","I am building an application that helps people write Я"));
        assert!(!allowed("claude","I want to create a text rewriting application in Python"));
        assert!(!allowed("chrome","I want to create a text rewriting application in"));
        assert!(cases.len() < 100 && cases.iter().all(|case| case.text.chars().count() <= 53));
    }
    #[test]
    fn cli_requires_authorization_time_floor_and_explicit_unique_apply_ids() {
        let valid = args("inspect");
        let parsed = options(&valid).unwrap();
        assert!(parsed.data.is_absolute() && parsed.plan.is_absolute());
        let mut old = valid.clone(); old[5] = "0".into(); assert!(options(&old).is_err());
        let mut no_guard = valid.clone(); no_guard[1] = "0".into(); assert!(options(&no_guard).is_err());
        assert!(options(&args("apply")).is_err());
        let mut apply = args("apply"); apply.extend(["--generation","0","--ids","1,1"].map(str::to_owned));
        assert!(options(&apply).is_err());
    }
    #[test]
    fn plan_has_only_metadata_and_selection_fails_if_snapshot_or_count_changed() {
        use std::{fs, time::{SystemTime,UNIX_EPOCH}};
        use writepilot_store::{Key,Opened};
        let directory = std::env::temp_dir().join(format!("test-records-cleanup-test-{}-{}",std::process::id(),SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir(&directory).unwrap();
        let store = match Store::open(&directory.join("test.db"),&Key::from_bytes([17;32])).unwrap() { Opened::Ready(store)=>store,_=>panic!("fixture store unavailable") };
        let text = "I want to create a text rewriting application in";
        store.add("claude",None,"claude",text,true,EARLIEST_TEST+1).unwrap();
        store.add("claude",None,"claude","unrelated private fixture",false,EARLIEST_TEST+2).unwrap();
        let cases = catalogue(); let (generation,matches) = inspect(&store,EARLIEST_TEST,&cases).unwrap();
        assert_eq!(matches.len(),1);
        let plan = plan_json(EARLIEST_TEST,generation,&matches,&cases);
        assert!(!plan.contains(text) && !plan.contains("unrelated private fixture"));
        let mut opt = options(&args("inspect")).unwrap(); opt.mode=Mode::Apply; opt.generation=Some(generation.value()); opt.ids.insert(matches[0].id);
        assert_eq!(selected(&opt,generation,&matches,&cases,&plan).unwrap().len(),1);
        assert!(selected(&opt,generation,&matches,&cases,&format!("{plan} ")).is_err());
        opt.generation=Some(generation.value()+1); assert!(selected(&opt,generation,&matches,&cases,&plan).is_err());
        opt.generation=Some(generation.value()); store.add("claude",None,"claude",text,true,EARLIEST_TEST+1).unwrap();
        let (_,duplicated) = inspect(&store,EARLIEST_TEST,&cases).unwrap();
        let duplicate_plan = plan_json(EARLIEST_TEST,generation,&duplicated,&cases);
        assert!(selected(&opt,generation,&duplicated,&cases,&duplicate_plan).is_err());
        assert_eq!(store.texts(100).unwrap().records.len(),3);
        drop(store); fs::remove_dir_all(directory).unwrap();
    }
}
