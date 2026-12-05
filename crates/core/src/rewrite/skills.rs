//! Editable Rewrite instructions. Built-in defaults remain independent of files; the application explicitly loads
//! `skills.json` beside its executable and passes the selected configuration into `build_with_skills`.

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use super::{Length, Tone};

pub const FILE_NAME: &str = "skills.json";
pub const MAX_FILE_BYTES: usize = 65_536;
const MAX_BLOCK_BYTES: usize = 8192;
const MAX_LINES: usize = 256;
const BUILTIN_JSON: &str = include_str!("../../assets/skills.json");
const LEGACY_JSON: &str = include_str!("../../assets/skills-defaults-20261115.json");
pub const LEGACY_BACKUP_FILE_NAME: &str = "skills.pre-20261116.json";
/// Defaults shipped from 16 to 19 November 2026; replaced by the Improve text of 20 November.
const DEFAULTS_20261116_JSON: &str = include_str!("../../assets/skills-defaults-20261116.json");
pub const DEFAULTS_20261116_BACKUP_FILE_NAME: &str = "skills.pre-20261120.json";
/// Defaults shipped on 20 November 2026; replaced by the rewriting line of Improve. The
/// backup name differs from the one of 16 November, which may already be beside the user's file.
const DEFAULTS_20261120_JSON: &str = include_str!("../../assets/skills-defaults-20261120.json");
pub const DEFAULTS_20261120_BACKUP_FILE_NAME: &str = "skills.pre-20261120-2.json";
/// Every earlier factory file and where its exact bytes are kept when it is replaced by the current defaults. Only a
/// file byte-equal to one of them (LF or CRLF) is replaced; a file the user changed in any way is left as it is.
const PAST_DEFAULTS: [(&str, &str); 3] = [
    (LEGACY_JSON, LEGACY_BACKUP_FILE_NAME),
    (DEFAULTS_20261116_JSON, DEFAULTS_20261116_BACKUP_FILE_NAME),
    (DEFAULTS_20261120_JSON, DEFAULTS_20261120_BACKUP_FILE_NAME),
];

/// Arrays stay readable in JSON; joining once also gives the pure builder stable borrowed instruction text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Vec<String>", into = "Vec<String>")]
pub struct Instruction {
    lines: Vec<String>,
    text: String,
}

impl From<Vec<String>> for Instruction {
    fn from(lines: Vec<String>) -> Self { Self { text: lines.join("\n"), lines } }
}

impl From<Instruction> for Vec<String> {
    fn from(instruction: Instruction) -> Self { instruction.lines }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tones {
    friendly: Instruction,
    neutral: Instruction,
    professional: Instruction,
    natural: Instruction,
    concise: Instruction,
    kind: Instruction,
    casual: Instruction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lengths {
    same: Instruction,
    shorter: Instruction,
    longer: Instruction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Skills {
    version: u32,
    pub editor: Instruction,
    /// Explicit Tone template; old version-1/custom files keep using editor when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style_editor: Option<Instruction>,
    /// The form of address for a Russian draft: put at `{address}` of the editor only when the draft is
    /// Cyrillic, because its Russian words turned English drafts into Russian. Files without it keep their editor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<Instruction>,
    pub proofread: Instruction,
    pub translate: Instruction,
    pub tone_priority: Instruction,
    tones: Tones,
    lengths: Lengths,
}

impl Instruction {
    pub fn text(&self) -> &str { &self.text }

    fn valid(&self) -> bool {
        !self.text.trim().is_empty() && self.text.len() <= MAX_BLOCK_BYTES && self.lines.len() <= MAX_LINES
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillsError(&'static str);

impl fmt::Display for SkillsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.0) }
}

impl std::error::Error for SkillsError {}

impl Default for Skills {
    fn default() -> Self { Self::builtin().clone() }
}

impl Skills {
    pub fn builtin() -> &'static Self {
        static DEFAULTS: OnceLock<Skills> = OnceLock::new();
        DEFAULTS.get_or_init(|| Self::parse(BUILTIN_JSON.as_bytes()).expect("embedded Rewrite skills must be valid"))
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, SkillsError> {
        if bytes.len() > MAX_FILE_BYTES { return Err(SkillsError("skills.json exceeds 64 KiB")); }
        let skills: Self = serde_json::from_slice(bytes).map_err(|_| SkillsError("skills.json is not valid instruction JSON"))?;
        skills.validate()?;
        Ok(skills)
    }

    pub fn tone(&self, tone: Tone) -> &str {
        match tone {
            Tone::Friendly => self.tones.friendly.text(),
            Tone::Neutral => self.tones.neutral.text(),
            Tone::Professional => self.tones.professional.text(),
            Tone::Natural => self.tones.natural.text(),
            Tone::Concise => self.tones.concise.text(),
            Tone::Kind => self.tones.kind.text(),
            Tone::Casual => self.tones.casual.text(),
        }
    }

    pub fn length(&self, length: Length) -> &str {
        match length {
            Length::Same => self.lengths.same.text(),
            Length::Shorter => self.lengths.shorter.text(),
            Length::Longer => self.lengths.longer.text(),
        }
    }

    fn validate(&self) -> Result<(), SkillsError> {
        if self.version != 1 { return Err(SkillsError("skills.json has an unsupported version")); }
        let blocks = [
            &self.editor, &self.proofread, &self.translate, &self.tone_priority,
            &self.tones.friendly, &self.tones.neutral, &self.tones.professional, &self.tones.natural,
            &self.tones.concise, &self.tones.kind, &self.tones.casual,
            &self.lengths.same, &self.lengths.shorter, &self.lengths.longer,
        ];
        if blocks.into_iter().chain(self.style_editor.iter()).chain(self.address.iter()).any(|block| !block.valid()) {
            return Err(SkillsError("skills.json contains an empty or oversized instruction block"));
        }
        for (template, placeholder) in [
            (self.editor.text(), "{tone}"), (self.editor.text(), "{length}"),
            (self.translate.text(), "{language}"), (self.tone_priority.text(), "{tone}"),
        ] {
            if !template.contains(placeholder) { return Err(SkillsError("skills.json is missing a required instruction placeholder")); }
        }
        if let Some(style) = self.style_editor.as_ref() {
            if !style.text().contains("{tone}") || !style.text().contains("{length}") {
                return Err(SkillsError("skills.json is missing a required instruction placeholder"));
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct Loaded {
    pub skills: Skills,
    /// A fixed diagnostic without prompt values or file contents; the application may report/log it.
    pub diagnostic: Option<String>,
}

fn read_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let file = File::open(path).map_err(|_| "skills.json could not be read".to_string())?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1).read_to_end(&mut bytes).map_err(|_| "skills.json could not be read".to_string())?;
    Ok(bytes)
}

fn read(path: &Path) -> Result<Skills, String> {
    Skills::parse(&read_bytes(path)?).map_err(|error| error.to_string())
}

/// The backup name of the past factory file `bytes` is byte-equal to, if any.
fn pristine_past(bytes: &[u8]) -> Option<&'static str> {
    static VERSIONS: OnceLock<Vec<(Vec<u8>, &'static str)>> = OnceLock::new();
    // Only normalize the immutable embedded reference: Git may check it out with CRLF on Windows.
    // User bytes are never normalized, parsed-and-reserialized, trimmed or semantically matched.
    let versions = VERSIONS.get_or_init(|| {
        PAST_DEFAULTS.iter().flat_map(|(json, backup)| {
            let lf = json.replace("\r\n", "\n");
            [(lf.as_bytes().to_vec(), *backup), (lf.replace('\n', "\r\n").into_bytes(), *backup)]
        }).collect()
    });
    versions.iter().find(|(known, _)| bytes == known.as_slice()).map(|(_, backup)| *backup)
}

fn writable_regular_file(path: &Path) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(path).map_err(|_| "skills.json migration source could not be inspected".to_string())?;
    if !metadata.file_type().is_file() || metadata.permissions().readonly() {
        return Err("skills.json migration source is not a writable regular file".into());
    }
    Ok(())
}

struct ReplacementTemp { path: PathBuf, file: Option<File> }
impl Drop for ReplacementTemp {
    fn drop(&mut self) {
        drop(self.file.take()); // Close before removing on Windows, including every write/sync failure.
        let _ = std::fs::remove_file(&self.path);
    }
}
impl ReplacementTemp {
    fn create(path: &Path) -> Result<Self, String> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        for _ in 0..16 {
            let sequence = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
            let path = path.with_file_name(format!(".skills-migrate-20261116-{}-{time}-{sequence}.tmp", std::process::id()));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => return Ok(Self { path, file: Some(file) }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => return Err("skills.json migration temporary file could not be created".into()),
            }
        }
        Err("skills.json migration temporary name could not be reserved".into())
    }
}

fn migrate_pristine(path: &Path, original: &[u8], defaults: &[u8]) -> Result<(), String> {
    let Some(backup_name) = pristine_past(original) else {
        return Err("skills.json migration source is not pristine past defaults".into());
    };
    writable_regular_file(path)?;
    let backup = path.with_file_name(backup_name);
    match OpenOptions::new().write(true).create_new(true).open(&backup) {
        Ok(mut file) => file.write_all(original).and_then(|_| file.sync_all())
            .map_err(|_| "skills.json migration backup could not be written".to_string())?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let regular = std::fs::symlink_metadata(&backup).is_ok_and(|m| m.file_type().is_file());
            if !regular || read_bytes(&backup).ok().as_deref() != Some(original) {
                return Err("skills.json migration backup differs or could not be verified".into());
            }
        }
        Err(_) => return Err("skills.json migration backup could not be created".into()),
    }
    let mut temp = ReplacementTemp::create(path)?;
    let file = temp.file.as_mut().expect("new replacement owns its open file");
    file.write_all(defaults).and_then(|_| file.sync_all())
        .map_err(|_| "skills.json migration replacement could not be written".to_string())?;
    drop(temp.file.take());
    writable_regular_file(path)?;
    if read_bytes(path)?.as_slice() != original { return Err("skills.json changed before defaults migration".into()); }
    // The process-local loader lock serializes our own calls. This final read is not an external-editor CAS.
    std::fs::rename(&temp.path, path).map_err(|_| "skills.json migration replacement could not be installed".to_string())
}

/// Creates missing defaults, migrates only the exact LF/CRLF bytes of a past factory file ([`PAST_DEFAULTS`]), and
/// reloads on every call.
/// A migration failure keeps/readbacks the old on-disk policy with a fixed diagnostic. Custom/unrecognized files
/// are never rewritten; malformed/inaccessible files keep the existing embedded-default fallback contract.
pub fn load_or_create(path: &Path) -> Loaded {
    load_with_defaults(path, BUILTIN_JSON.as_bytes(), Skills::builtin())
}

fn load_with_defaults(path: &Path, defaults: &[u8], fallback: &Skills) -> Loaded {
    static LOAD: Mutex<()> = Mutex::new(());
    let _load = LOAD.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let loaded = (|| {
        if !path.exists() {
            match OpenOptions::new().write(true).create_new(true).open(path) {
                Ok(mut file) => file.write_all(defaults).map_err(|_| "skills.json defaults could not be written".to_string())?,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {},
                Err(_) => return Err("skills.json defaults could not be created".to_string()),
            }
        }
        let original = read_bytes(path)?;
        let old = Skills::parse(&original).map_err(|error| error.to_string())?;
        if pristine_past(&original).is_none() || pristine_past(defaults).is_some() {
            return Ok(Loaded { skills: old, diagnostic: None });
        }
        match migrate_pristine(path, &original, defaults) {
            Ok(()) => match read(path) {
                Ok(skills) => Ok(Loaded { skills, diagnostic: None }),
                Err(_) => Ok(Loaded { skills: old, diagnostic: Some("skills.json migrated defaults could not be reloaded".into()) }),
            },
            Err(diagnostic) => Ok(Loaded { skills: read(path).unwrap_or(old), diagnostic: Some(diagnostic) }),
        }
    })();
    match loaded {
        Ok(loaded) => loaded,
        Err(diagnostic) => Loaded { skills: fallback.clone(), diagnostic: Some(diagnostic) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rewrite::{Action, RewriteContext, build, build_with_skills};
    use serde_json::Value;
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Temp(std::path::PathBuf);
    impl Temp {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!("writepilot-skills-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn file(&self) -> std::path::PathBuf { self.0.join(FILE_NAME) }
    }
    impl Drop for Temp { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }

    #[test]
    fn immutable_legacy_defaults_preserve_every_pre_extraction_request_exactly() {
        let expected: Vec<Value> = serde_json::from_str(include_str!("../../assets/skills-default-request-hashes.json")).unwrap();
        assert_eq!(expected.len(), 14);
        let ctx = RewriteContext {
            tone: Tone::Casual, length: Length::Longer,
            spellcheck_words: crate::spelling::Words::default(),
            instructions: "Prefer clear prose.".into(), app_instructions: "Use a calm voice.".into(),
            language: "Russian".into(), profile: "Uses short paragraphs.".into(),
            screen: "A synthetic release plan.".into(), clipboard: "A synthetic note.".into(),
        };
        let legacy = Skills::parse(LEGACY_JSON.as_bytes()).unwrap();
        for case in expected {
            let action: Action = serde_json::from_value(case["action"].clone()).unwrap();
            let request = build_with_skills("Проверьте parser.rs и отправьте отчёт Anna до 17:00.", &action, &ctx, &legacy).unwrap();
            let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&request).unwrap()));
            assert_eq!(hash, case["sha256"].as_str().unwrap(), "pre-extraction request for {action:?}");
        }
    }

    #[test]
    fn default_non_style_requests_retain_the_legacy_editor_and_language_contract() {
        // Improve, Shorter, Longer and Custom use the editor text of 20 November; Fix and Translate keep theirs.
        let legacy = Skills::parse(LEGACY_JSON.as_bytes()).unwrap();
        let ctx = RewriteContext::default();
        for action in [Action::Fix, Action::Translate(crate::rewrite::TranslationLanguage::English)] {
            let source = "привет, отчет почти готов и мы отправим его в пятницу";
            assert_eq!(build(source, &action, &ctx).unwrap(), build_with_skills(source, &action, &ctx, &legacy).unwrap(),
                "Style defaults must not change the established generic request for {action:?}");
        }
    }

    fn next_defaults() -> (Vec<u8>, Skills) {
        let mut value: Value = serde_json::from_str(LEGACY_JSON).unwrap();
        value["tones"]["professional"] = serde_json::json!(["Synthetic next default: precise domain language, preserve familiar address."]);
        let bytes = serde_json::to_vec_pretty(&value).unwrap();
        let skills = Skills::parse(&bytes).unwrap();
        (bytes, skills)
    }

    #[test]
    fn pristine_legacy_lf_and_crlf_migrate_with_exact_backup_and_reload() {
        let lf = LEGACY_JSON.replace("\r\n", "\n").into_bytes();
        let crlf = String::from_utf8(lf.clone()).unwrap().replace('\n', "\r\n").into_bytes();
        assert_eq!(format!("{:x}", Sha256::digest(&lf)), "89e7f959ea258b1512c052d6aea8ad7031ec85b1b28176ece0758c1e2478a11a");
        assert_eq!(format!("{:x}", Sha256::digest(&crlf)), "fbf86ce357510d36d25e5259e42d85cadeec2dd2fab3360698e221c129664ba0");
        let (next_bytes, next_skills) = next_defaults();
        for (index, old) in [lf, crlf].into_iter().enumerate() {
            let tmp = Temp::new(); let path = tmp.file(); let backup = tmp.0.join(LEGACY_BACKUP_FILE_NAME);
            std::fs::write(&path, &old).unwrap();
            if index == 1 { std::fs::write(&backup, &old).unwrap(); }
            let loaded = load_with_defaults(&path, &next_bytes, &next_skills);
            assert!(std::fs::read(&path).unwrap() == next_bytes, "a byte-pristine legacy file must receive the new defaults");
            assert!(loaded.diagnostic.is_none()); assert_eq!(loaded.skills, next_skills);
            assert_eq!(std::fs::read(&backup).unwrap(), old, "the exact original newline bytes are retained");
            let reloaded = load_with_defaults(&path, &next_bytes, &next_skills);
            assert!(reloaded.diagnostic.is_none()); assert_eq!(reloaded.skills, next_skills);
            assert_eq!(std::fs::read(&backup).unwrap(), old);
            assert_eq!(std::fs::read_dir(&tmp.0).unwrap().count(), 2, "no owned replacement temp survives");
        }
    }

    #[test]
    fn the_factory_file_of_16_november_receives_the_new_improve_text_and_edited_files_stay() {
        // A file kept on 20 November is the CRLF form of the 16 November defaults, byte for byte.
        let lf = DEFAULTS_20261116_JSON.replace("\r\n", "\n").into_bytes();
        let crlf = String::from_utf8(lf.clone()).unwrap().replace('\n', "\r\n").into_bytes();
        assert_eq!(format!("{:x}", Sha256::digest(&lf)), "cbe3f90d280c7e727f1927bb0ec7f87e6fb105085a069758ede4a68bc6a012f0");
        assert_eq!(format!("{:x}", Sha256::digest(&crlf)), "7d17a74d19263ef16baf3e3010334f5e92999d3fdab387f36694f13f810d09b6");
        for old in [lf.clone(), crlf] {
            let tmp = Temp::new(); let path = tmp.file();
            // the backup of the earlier migration is already beside it and stays as it is
            std::fs::write(tmp.0.join(LEGACY_BACKUP_FILE_NAME), LEGACY_JSON).unwrap();
            std::fs::write(&path, &old).unwrap();
            let loaded = load_or_create(&path);
            assert!(loaded.diagnostic.is_none(), "{:?}", loaded.diagnostic);
            assert_eq!(std::fs::read(&path).unwrap(), BUILTIN_JSON.as_bytes());
            assert!(loaded.skills.editor.text().starts_with("You are a careful editor. Compose a new text from the user's draft"));
            assert_eq!(std::fs::read(tmp.0.join(DEFAULTS_20261116_BACKUP_FILE_NAME)).unwrap(), old);
            assert_eq!(std::fs::read(tmp.0.join(LEGACY_BACKUP_FILE_NAME)).unwrap(), LEGACY_JSON.as_bytes());
            assert_eq!(load_or_create(&path).skills, *Skills::builtin(), "the next load keeps the new defaults");
        }
        // One block changed by the user: the whole file stays, so do his old editor and his own block.
        let mut value: Value = serde_json::from_slice(&lf).unwrap();
        value["tones"]["kind"] = serde_json::json!(["My own kind tone."]);
        let edited = serde_json::to_vec_pretty(&value).unwrap();
        let tmp = Temp::new(); let path = tmp.file();
        std::fs::write(&path, &edited).unwrap();
        let loaded = load_or_create(&path);
        assert!(loaded.diagnostic.is_none());
        assert_eq!(std::fs::read(&path).unwrap(), edited);
        assert_eq!(loaded.skills.tone(Tone::Kind), "My own kind tone.");
        assert!(loaded.skills.editor.text().starts_with("You are a careful paragraph editor."));
        assert!(!tmp.0.join(DEFAULTS_20261116_BACKUP_FILE_NAME).exists());
        // A file of the 15 November defaults goes straight to the current ones with its own backup name.
        let tmp = Temp::new(); let path = tmp.file();
        std::fs::write(&path, LEGACY_JSON).unwrap();
        assert!(load_or_create(&path).diagnostic.is_none());
        assert_eq!(std::fs::read(&path).unwrap(), BUILTIN_JSON.as_bytes());
        assert_eq!(std::fs::read(tmp.0.join(LEGACY_BACKUP_FILE_NAME)).unwrap(), LEGACY_JSON.as_bytes());
        assert!(!tmp.0.join(DEFAULTS_20261116_BACKUP_FILE_NAME).exists());
    }

    #[test]
    fn the_factory_file_of_20_november_receives_the_rewriting_line_of_improve() {
        // A file kept on the evening of 20 November: the CRLF form of the defaults of 20 November, byte for byte
        // (10182 bytes, SHA-256 c04a2bda…), with both earlier backups beside it.
        let lf = DEFAULTS_20261120_JSON.replace("\r\n", "\n").into_bytes();
        let crlf = String::from_utf8(lf.clone()).unwrap().replace('\n', "\r\n").into_bytes();
        assert_eq!(crlf.len(), 10182);
        assert!(format!("{:x}", Sha256::digest(&crlf)).starts_with("c04a2bdada8f5887"));
        for old in [lf, crlf] {
            let tmp = Temp::new(); let path = tmp.file();
            std::fs::write(tmp.0.join(LEGACY_BACKUP_FILE_NAME), LEGACY_JSON).unwrap();
            std::fs::write(tmp.0.join(DEFAULTS_20261116_BACKUP_FILE_NAME), DEFAULTS_20261116_JSON).unwrap();
            std::fs::write(&path, &old).unwrap();
            let loaded = load_or_create(&path);
            assert!(loaded.diagnostic.is_none(), "{:?}", loaded.diagnostic);
            assert_eq!(std::fs::read(&path).unwrap(), BUILTIN_JSON.as_bytes());
            assert!(loaded.skills.editor.text().contains("This is rewriting, not proofreading: rephrase words and sentences wherever a more precise or clearer formulation exists. Returning the draft unchanged, or with only spelling and punctuation fixes, is wrong."));
            assert_eq!(std::fs::read(tmp.0.join(DEFAULTS_20261120_BACKUP_FILE_NAME)).unwrap(), old);
            assert_eq!(std::fs::read(tmp.0.join(DEFAULTS_20261116_BACKUP_FILE_NAME)).unwrap(), DEFAULTS_20261116_JSON.as_bytes());
            assert_eq!(std::fs::read(tmp.0.join(LEGACY_BACKUP_FILE_NAME)).unwrap(), LEGACY_JSON.as_bytes());
        }
        // A file of 16 November goes straight to the current defaults under its own backup name.
        let tmp = Temp::new(); let path = tmp.file();
        std::fs::write(&path, DEFAULTS_20261116_JSON).unwrap();
        assert!(load_or_create(&path).diagnostic.is_none());
        assert_eq!(std::fs::read(&path).unwrap(), BUILTIN_JSON.as_bytes());
        assert!(!tmp.0.join(DEFAULTS_20261120_BACKUP_FILE_NAME).exists());
    }

    #[test]
    fn reformatted_and_custom_legacy_skills_are_loaded_without_migration() {
        let tmp = Temp::new(); let path = tmp.file();
        let (next_bytes, next_skills) = next_defaults();
        let mut value: Value = serde_json::from_str(LEGACY_JSON).unwrap();
        for user_instruction in [None, Some("Private user instruction remains unchanged.")] {
            if let Some(text) = user_instruction { value["proofread"] = serde_json::json!([text]); }
            let custom = serde_json::to_vec(&value).unwrap();
            std::fs::write(&path, &custom).unwrap();
            let loaded = load_with_defaults(&path, &next_bytes, &next_skills);
            assert!(loaded.diagnostic.is_none()); assert_eq!(loaded.skills, Skills::parse(&custom).unwrap());
            assert_eq!(std::fs::read(&path).unwrap(), custom);
            assert!(!tmp.0.join(LEGACY_BACKUP_FILE_NAME).exists());
        }
    }

    #[test]
    fn conflicting_backup_or_readonly_source_keeps_old_file_and_old_loaded_policy() {
        let (next_bytes, next_skills) = next_defaults();
        let old = LEGACY_JSON.as_bytes(); let old_skills = Skills::parse(old).unwrap();
        let conflict = Temp::new(); let backup = conflict.0.join(LEGACY_BACKUP_FILE_NAME);
        std::fs::write(conflict.file(), old).unwrap(); std::fs::write(&backup, b"unrelated prior backup").unwrap();
        let loaded = load_with_defaults(&conflict.file(), &next_bytes, &next_skills);
        assert!(loaded.diagnostic.is_some(), "a different existing backup must refuse migration explicitly");
        assert_eq!(loaded.skills, old_skills); assert_eq!(std::fs::read(conflict.file()).unwrap(), old);
        assert_eq!(std::fs::read(backup).unwrap(), b"unrelated prior backup");
        let readonly = Temp::new(); let path = readonly.file(); std::fs::write(&path, old).unwrap();
        let original_permissions = std::fs::metadata(&path).unwrap().permissions();
        let mut permissions = original_permissions.clone(); permissions.set_readonly(true); std::fs::set_permissions(&path, permissions).unwrap();
        let loaded = load_with_defaults(&path, &next_bytes, &next_skills);
        let unchanged = std::fs::read(&path).unwrap() == old;
        std::fs::set_permissions(&path, original_permissions).unwrap();
        assert!(loaded.diagnostic.is_some()); assert_eq!(loaded.skills, old_skills); assert!(unchanged);
    }

    #[test]
    fn a_loaded_override_changes_the_real_builder_without_changing_the_pure_default() {
        let mut value: Value = serde_json::from_str(BUILTIN_JSON).unwrap();
        value["proofread"] = serde_json::json!(["Synthetic custom proofreading instruction."]);
        let skills = Skills::parse(&serde_json::to_vec(&value).unwrap()).unwrap();
        let ctx = RewriteContext::default();
        let configured = build_with_skills("Text.", &Action::Fix, &ctx, &skills).unwrap();
        assert_eq!(configured.instruction, "Synthetic custom proofreading instruction.");
        assert!(build("Text.", &Action::Fix, &ctx).unwrap().instruction.starts_with("You are a careful proofreader."));
        assert_eq!(configured.text, build("Text.", &Action::Fix, &ctx).unwrap().text);
    }

    #[test]
    fn optional_style_editor_changes_only_explicit_tone_and_legacy_keeps_its_editor() {
        let legacy = Skills::parse(LEGACY_JSON.as_bytes()).unwrap();
        assert!(serde_json::to_value(&legacy).unwrap().get("style_editor").is_none(), "absent optional blocks stay absent on serialization");
        let mut value: Value = serde_json::from_str(LEGACY_JSON).unwrap();
        value["style_editor"] = serde_json::json!(["Synthetic Tone-only rewrite. Tone={tone}. Length={length}."]);
        let configured = Skills::parse(&serde_json::to_vec(&value).unwrap()).unwrap();
        let ctx = RewriteContext::default();
        let source = "An explicit synthetic source.";
        let action = Action::Tone(Tone::Professional);
        let styled = build_with_skills(source, &action, &ctx, &configured).unwrap();
        assert!(styled.instruction.starts_with("Synthetic Tone-only rewrite."), "Tone must use its explicit style_editor block");
        assert!(!styled.instruction.contains("{tone}") && !styled.instruction.contains("{length}"));
        assert_eq!(styled.text, build_with_skills(source, &action, &ctx, &legacy).unwrap().text);
        for unaffected in [Action::Improve, Action::Fix] {
            assert_eq!(build_with_skills(source, &unaffected, &ctx, &configured).unwrap(),
                build_with_skills(source, &unaffected, &ctx, &legacy).unwrap(), "style_editor must not change {unaffected:?}");
        }
    }

    #[test]
    fn creation_and_reload_preserve_user_edits_instead_of_reinstalling_defaults() {
        let tmp = Temp::new();
        assert!(load_or_create(&tmp.file()).diagnostic.is_none());
        let mut value: Value = serde_json::from_str(BUILTIN_JSON).unwrap();
        for instruction in ["First user override.", "Second user override after saving."] {
            value["proofread"] = serde_json::json!([instruction]);
            let bytes = serde_json::to_vec_pretty(&value).unwrap();
            std::fs::write(tmp.file(), &bytes).unwrap();
            let loaded = load_or_create(&tmp.file());
            assert!(loaded.diagnostic.is_none());
            assert_eq!(loaded.skills.proofread.text(), instruction);
            assert_eq!(std::fs::read(tmp.file()).unwrap(), bytes, "existing user file is never overwritten");
        }
    }

    #[test]
    fn malformed_oversized_and_incompatible_files_fall_back_without_exposing_contents() {
        let tmp = Temp::new();
        let mut incompatible: Value = serde_json::from_str(BUILTIN_JSON).unwrap();
        incompatible["version"] = serde_json::json!(2);
        let mut missing_target: Value = serde_json::from_str(BUILTIN_JSON).unwrap();
        missing_target["translate"] = serde_json::json!(["Missing target language placeholder."]);
        let mut oversized_block: Value = serde_json::from_str(BUILTIN_JSON).unwrap();
        oversized_block["proofread"] = serde_json::json!(["x".repeat(MAX_BLOCK_BYTES + 1)]);
        let mut invalid_files = vec![
            b"{\"PRIVATE_CONFIG_VALUE\": broken".to_vec(), vec![b'x'; MAX_FILE_BYTES + 1],
            serde_json::to_vec(&incompatible).unwrap(), serde_json::to_vec(&missing_target).unwrap(), serde_json::to_vec(&oversized_block).unwrap(),
        ];
        for lines in [vec![String::new()], vec!["x".repeat(MAX_BLOCK_BYTES + 1)], vec!["{tone}".into()], vec!["{length}".into()]] {
            let mut value: Value = serde_json::from_str(BUILTIN_JSON).unwrap();
            value["style_editor"] = serde_json::json!(lines);
            invalid_files.push(serde_json::to_vec(&value).unwrap());
        }
        for bytes in invalid_files {
            std::fs::write(tmp.file(), &bytes).unwrap();
            let loaded = load_or_create(&tmp.file());
            assert!(loaded.skills == Skills::default(), "invalid files must retain the existing default fallback");
            assert!(!loaded.diagnostic.unwrap().contains("PRIVATE_CONFIG_VALUE"));
            assert_eq!(std::fs::read(tmp.file()).unwrap(), bytes, "invalid user files are preserved for correction");
        }
        let unavailable = load_or_create(&tmp.0.join("absent-parent").join(FILE_NAME));
        assert_eq!(unavailable.skills, Skills::default());
        assert!(unavailable.diagnostic.is_some());
    }
}
