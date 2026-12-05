//! Corpus tests of the secret filter and the recorder together; the corpus is in [`super::samples`].

use super::record::{MAX_CHARS, Recorder, Sample};
use super::samples::{PEM, PROSE, assert_gone, corpus, phrases};
use super::secrets::redact;
use crate::rules::{RuleKey, Rules};
use crate::suggest::{AppRule, Field, Settings};

fn rules(entries: &[(RuleKey, AppRule)]) -> Rules {
    let mut r = Rules::default();
    for (key, rule) in entries {
        assert!(r.set(key.clone(), rule.clone()), "{key:?}");
    }
    r
}

#[test]
fn every_secret_of_the_corpus_is_cut_out_of_russian_and_english_prose() {
    for (what, secret, core, _) in corpus() {
        for text in phrases(secret) {
            let r = redact(&text);
            assert_gone(&r.text, core, what);
            assert!(r.removed >= 1, "{what}");
            // the rest of the text stays
            assert!(r.text.contains("только никому не показывай") || r.text.contains("Please store it somewhere safe"), "{what}: {:?}", r.text);
        }
    }
}

#[test]
fn gitleaks_rules_themselves_catch_the_formats_they_know() {
    for (what, secret, _, by_gitleaks) in corpus().into_iter().filter(|c| c.3) {
        assert!(by_gitleaks);
        for text in phrases(secret) {
            assert!(super::secrets::tests::gitleaks_finds(&text), "{what}: no gitleaks rule matched {text:?}");
        }
    }
}

#[test]
fn passwords_in_prose_are_cut_out_and_the_sentence_stays() {
    for (text, password) in PROSE {
        let r = redact(text);
        assert_gone(&r.text, password, text);
        assert_eq!(r.removed, 1, "{text} -> {:?}", r.text);
    }
    assert_eq!(redact("Напоминаю, пароль: Qwerty123, не забудь.").text, "Напоминаю, пароль: не забудь.");
    assert_eq!(redact("the password is hunter2 and it works").text, "the password is and it works");
}

#[test]
fn a_pem_key_is_removed_across_its_lines_and_an_unfinished_one_to_the_end() {
    let text = format!("Ключ ниже.\n{PEM}\nДальше обычный текст письма.");
    assert_eq!(redact(&text).text, "Ключ ниже.\n\nДальше обычный текст письма.");
    let unfinished = "Вставляю ключ:\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW";
    assert_eq!(redact(unfinished).text, "Вставляю ключ:\n");
}

#[test]
fn ordinary_text_stays_byte_for_byte() {
    let texts = [
        "Привет! Встречаемся завтра в 15:30 у входа в офис, захвати, пожалуйста, документы.",
        "The meeting is moved to Thursday, 12 November 2026, at 10:00 in room 4B.",
        "Мой телефон +7 (916) 123-45-67, рабочий 8 800 555 35 35, звони после обеда.",
        "Call me at +1 415-555-0198 or +44 20 7946 0958 any time tomorrow.",
        "Дата подписания 12.11.2026, срок действия до 2027-11-12 включительно.",
        "Номер заказа 4532015112830368, оплата прошла, доставка в пятницу.",
        "Order #1234567890123 has shipped and should arrive by Monday.",
        "Смотри видео https://www.youtube.com/watch?v=dQw4w9WgXcQ и документ https://docs.google.com/document/d/1aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789/edit",
        "Search results: https://example.com/search?q=rust+regex&page=2 and https://github.com/rust-lang/regex/issues/1234.",
        "Забыл пароль от почты, напомни, как его восстановить через телефон.",
        "Please reset your password and try again, the password manager will remember it.",
        "The API is stable, the token budget is fine and the secret, as you know, is patience.",
        "Версия WritePilot_v0.1.0-rc1 собрана, коммит 3f2a9c1 в ветке master.",
        "I will pass the exam tomorrow, then pin the new schedule on the board.",
        "Сумма 15 000 рублей, счёт № 2024-0117, ИНН 7707083893.",
    ];
    for t in texts {
        let r = redact(t);
        assert_eq!(r.text, t);
        assert_eq!(r.removed, 0, "{t}");
    }
}

// --- the recorder ---

fn on() -> Settings {
    Settings { record: true, ..Settings::default() }
}

const LONG: &str = "Добрый день, коллеги! Отправляю обновлённый план работ на следующую неделю.";

fn visit(r: &mut Recorder, f: &Field, settings: &Settings, accept: bool) -> Option<Sample> {
    assert_eq!(r.on_field(f, settings), None);
    if accept {
        assert_eq!(r.on_accepted(f, settings), None);
    }
    r.on_focus_lost(settings)
}

#[test]
fn a_visit_with_an_accepted_suggestion_gives_one_sample_of_the_whole_field() {
    let mut r = Recorder::new();
    let f = Field::text("Outlook.exe", 7, "Добрый день, коллеги! Отправляю обновлённый план", " работ на следующую неделю.");
    assert_eq!(
        visit(&mut r, &f, &on(), true),
        Some(Sample { app: "outlook".into(), domain: None, scope: "outlook".into(), text: LONG.into(), accepted: true })
    );
    // the site is the scope of a browser field
    let mut f = Field::text("chrome.exe", 1, LONG, "");
    f.domain = Some("mail.google.com".into());
    let s = visit(&mut r, &f, &on(), true).expect("recorded");
    assert_eq!((s.app.as_str(), s.domain.as_deref(), s.scope.as_str()), ("chrome", Some("mail.google.com"), "mail.google.com"));
}

#[test]
fn nothing_is_recorded_where_the_rules_say_never() {
    let f = Field::text("Outlook.exe", 7, LONG, "");
    let cases: Vec<(&str, Field, Settings)> = vec![
        ("recording off by default", f.clone(), Settings::default()),
        ("short text", Field::text("Outlook.exe", 7, "Ок, договорились на завтра", ""), on()),
        ("under 30 characters", Field::text("Outlook.exe", 7, "a b c d e f g h", ""), on()),
        ("password field", Field { password: true, ..f.clone() }, on()),
        ("search field", Field { search: true, ..f.clone() }, on()),
        ("password manager", Field { app: "KeePassXC.exe".into(), ..f.clone() }, on()),
        ("remote desktop", Field { app: "mstsc.exe".into(), ..f.clone() }, on()),
        ("terminal outside an agent prompt", Field { app: "WindowsTerminal.exe".into(), ..f.clone() }, on()),
        ("code editor not added", Field { app: "Code.exe".into(), ..f.clone() }, on()),
        (
            "recording off for the app",
            f.clone(),
            Settings { rules: rules(&[(RuleKey::App("outlook".into()), AppRule { recording_disabled: true, ..AppRule::default() })]), ..on() },
        ),
        (
            "excluded app",
            f.clone(),
            Settings { rules: rules(&[(RuleKey::App("outlook".into()), AppRule { excluded: true, ..AppRule::default() })]), ..on() },
        ),
        (
            "recording off for the site",
            Field { app: "chrome.exe".into(), domain: Some("bank.example.ru".into()), ..f.clone() },
            Settings { rules: rules(&[(RuleKey::Site("bank.example.ru".into()), AppRule { recording_disabled: true, ..AppRule::default() })]), ..on() },
        ),
        (
            "recording off for the browser covers its sites",
            Field { app: "chrome.exe".into(), domain: Some("mail.google.com".into()), ..f.clone() },
            Settings {
                rules: rules(&[
                    (RuleKey::App("chrome".into()), AppRule { recording_disabled: true, ..AppRule::default() }),
                    (RuleKey::Site("mail.google.com".into()), AppRule { instructions: "Formal.".into(), ..AppRule::default() }),
                ]),
                ..on()
            },
        ),
    ];
    for (what, field, settings) in cases {
        let mut r = Recorder::new();
        assert_eq!(visit(&mut r, &field, &settings, true), None, "{what}");
    }
    // the same field with the same settings is recorded once the rule allows it: the cases above fail for their reason
    assert!(visit(&mut Recorder::new(), &f, &on(), true).is_some());
    let mut agent = Field { app: "WindowsTerminal.exe".into(), ..f.clone() };
    agent.agent_prompt = true;
    assert!(visit(&mut Recorder::new(), &agent, &on(), true).is_some());
}

#[test]
fn read_only_interface_text_never_becomes_a_personalization_sample() {
    let settings=Settings{record_unaccepted:true,..on()};
    let writing=Field::text("msedge.exe",41,LONG,"");
    let labels=Field{read_only:true,before:"Dictate Chat Task Turn on settings and additional interface controls".into(),..writing.clone()};
    for accepted in [false,true] {
        assert_eq!(visit(&mut Recorder::new(),&labels,&settings,accepted),None);
        assert_eq!(visit(&mut Recorder::new(),&writing,&settings,accepted).unwrap().text,LONG);
    }
}

#[test]
fn read_only_transition_does_not_overwrite_or_flush_a_writable_visit() {
    let settings=Settings{record_unaccepted:true,..on()};
    let writing=Field::text("msedge.exe",41,LONG,"");
    for text in ["Dictate Chat Task Turn on settings and additional interface controls",""] {
        let mut recorder=Recorder::new();
        assert_eq!(recorder.on_accepted(&writing,&settings),None);
        let readonly=Field{read_only:true,before:text.into(),..writing.clone()};
        assert_eq!(recorder.on_field(&readonly,&settings),None);
        assert_eq!(recorder.on_focus_lost(&settings),None);
        assert_eq!(visit(&mut recorder,&writing,&settings,false).unwrap().text,LONG);
    }
}

#[test]
fn only_accepted_by_default_every_visit_with_the_toggle() {
    let f = Field::text("Outlook.exe", 7, LONG, "");
    assert_eq!(visit(&mut Recorder::new(), &f, &on(), false), None);
    let all = Settings { record_unaccepted: true, ..on() };
    let s = visit(&mut Recorder::new(), &f, &all, false).expect("recorded");
    assert!(!s.accepted);
}

#[test]
fn an_acceptance_does_not_carry_over_to_another_site_in_the_same_element() {
    let settings = on();
    let mut r = Recorder::new();
    let mut f = Field::text("chrome.exe", 3, LONG, "");
    f.domain = Some("mail.google.com".into());
    assert_eq!(r.on_accepted(&f, &settings), None);
    // the same element, another site: the first visit ends with its sample, the second has no acceptance
    let mut g = f.clone();
    g.domain = Some("docs.google.com".into());
    g.before = "Совсем другой документ, который я набираю без подсказок вообще.".into();
    let first = r.on_field(&g, &settings).expect("the first visit ended");
    assert_eq!(first.scope, "mail.google.com");
    assert_eq!(r.on_focus_lost(&settings), None);
}

#[test]
fn each_sent_message_of_a_chat_is_its_own_visit() {
    let settings = on();
    let mut r = Recorder::new();
    let f = Field::text("Telegram.exe", 5, "Привет! Завтра в десять встречаемся у метро, не опаздывай.", "");
    assert_eq!(r.on_accepted(&f, &settings), None);
    // sent: the input is empty again
    let empty = Field::text("Telegram.exe", 5, "", "");
    let s = r.on_field(&empty, &settings).expect("the message is a sample");
    assert_eq!(s.text, f.before);
    // the next message has no acceptance yet
    let next = Field::text("Telegram.exe", 5, "И захвати, пожалуйста, зарядку для ноутбука, моя сломалась.", "");
    assert_eq!(r.on_field(&next, &settings), None);
    assert_eq!(r.on_focus_lost(&settings), None);
}

#[test]
fn composing_and_unreadable_snapshots_do_not_change_the_text() {
    let settings = on();
    let mut r = Recorder::new();
    let f = Field::text("Outlook.exe", 7, LONG, "");
    r.on_accepted(&f, &settings);
    let composing = Field { composing: true, before: format!("{LONG} ｋａ"), ..f.clone() };
    r.on_field(&composing, &settings);
    let unreadable = Field { readable: false, before: String::new(), ..f.clone() };
    r.on_field(&unreadable, &settings);
    assert_eq!(r.on_focus_lost(&settings).map(|s| s.text), Some(LONG.to_string()));
}

#[test]
fn secrets_never_leave_the_recorder() {
    let all = Settings { record_unaccepted: true, ..on() };
    for (what, secret, core, _) in corpus() {
        for text in phrases(secret) {
            let f = Field::text("Outlook.exe", 1, &text, "");
            let s = visit(&mut Recorder::new(), &f, &all, false).unwrap_or_else(|| panic!("{what}: the rest of the text is long enough"));
            assert_gone(&s.text, core, what);
        }
    }
    for (text, password) in PROSE {
        let f = Field::text("Outlook.exe", 1, text, "");
        let s = visit(&mut Recorder::new(), &f, &all, false).unwrap_or_else(|| panic!("{text}"));
        assert_gone(&s.text, password, text);
    }
}

#[test]
fn secrets_are_found_before_the_cut_to_the_recorded_length() {
    // the cut alone would keep the password and drop the word «пароль» before it
    let mut rest = String::from("Lantern77 ");
    while rest.chars().count() < MAX_CHARS {
        rest.push_str("обычный текст письма без секретов ");
    }
    let rest: String = rest.chars().take(MAX_CHARS).collect();
    let text = format!("{}пароль: {rest}", "вступление к письму ".repeat(20));
    let naive: String = text.chars().skip(text.chars().count() - MAX_CHARS).collect();
    assert!(naive.starts_with("Lantern77") && !naive.contains("пароль"));
    let f = Field::text("Outlook.exe", 1, &text, "");
    let s = visit(&mut Recorder::new(), &f, &Settings { record_unaccepted: true, ..on() }, false).expect("recorded");
    assert_eq!(s.text.chars().count(), MAX_CHARS);
    assert!(!s.text.contains("Lantern77"));
    // a PEM key split by the cut is still removed whole
    let pem_text = format!("{PEM}\n{}", "конец письма ".repeat(150));
    let r = redact(&pem_text);
    assert_gone(&r.text, "DBQdUe8/JyPlASwb3o/Oh2YIH6Pm1aTGKLV8q6gjeAGJtox", "pem");
    let tail: String = pem_text.chars().skip(pem_text.chars().count() - MAX_CHARS).collect();
    assert!(tail.contains("PRIVATE KEY-----"), "the cut alone would have kept the end of the key");
}

#[test]
fn forget_drops_the_visit_in_progress() {
    let settings = on();
    let mut r = Recorder::new();
    let f = Field::text("Outlook.exe", 7, LONG, "");
    r.on_accepted(&f, &settings);
    r.forget();
    // the field still holds the text typed before the deletion: no sample, even with another acceptance
    let more = Field { before: format!("{LONG} И ещё одна строка."), ..f.clone() };
    assert_eq!(r.on_accepted(&more, &settings), None);
    assert_eq!(r.on_focus_lost(&settings), None);
    // after it, recording goes on
    assert!(visit(&mut r, &f, &settings, true).is_some());
}

// --- cards, passwords and tokens in harder shapes ---

#[test]
fn cards_with_any_spaces_dots_or_glued_to_letters() {
    for card in [
        "4892\u{a0}8801\u{a0}9373\u{a0}8497",
        "4892\u{202f}8801\u{202f}9373\u{202f}8497",
        "4892\u{2009}8801\u{2009}9373\u{2009}8497",
        "4892  8801  9373  8497",
        "4892.8801.9373.8497",
    ] {
        let text = format!("Оплати с карты {card}, спасибо большое заранее.");
        let r = redact(&text);
        assert_eq!(r.text, "Оплати с карты спасибо большое заранее.", "{card:?}");
    }
    let glued = redact("картa4892880193738497 спасибо большое заранее друг мой.");
    assert_eq!(glued.text, "спасибо большое заранее друг мой.");
    let colon = redact("Номер карты:4892880193738497 спасибо большое заранее друг.");
    assert_eq!(colon.text, "Номер спасибо большое заранее друг.");
    // three separators, or a digit right next to it, is not a card of this shape
    assert_eq!(redact("код 4892   8801   9373   8497 конец").removed, 0);
    assert_eq!(redact("код 4892 - 8801 - 9373 - 8497 конец").removed, 0);
    assert_eq!(redact("код 74892880193738497 конец").removed, 0);
}

#[test]
fn passwords_after_a_description_or_pass_with_a_separator() {
    for (text, password, out) in [
        ("Пароль от вайфая Qwerty2024 если что, заходи в гости.", "Qwerty2024", "Пароль от вайфая если что, заходи в гости."),
        ("пароль к почте Lantern77 только никому не говори.", "Lantern77", "пароль к почте только никому не говори."),
        ("My password for gmail is Hunter2xyz so please do not share it.", "Hunter2xyz", "My password for gmail is so please do not share it."),
        ("pass: Hunter2xyz for the server, please do not share it.", "Hunter2xyz", "pass: for the server, please do not share it."),
        ("пароль от почты: abcdefgh и всё.", "abcdefgh", "пароль от почты: и всё."),
        ("пароль\u{a0}Qwerty123 не забудь его завтра.", "Qwerty123", "пароль\u{a0}не забудь его завтра."),
        ("PIN\u{a0}7351 is the same as before.", "7351", "PIN\u{a0}is the same as before."),
        ("пароль：Qwerty123 не забудь его завтра.", "Qwerty123", "не забудь его завтра."),
    ] {
        let r = redact(text);
        assert_gone(&r.text, password, text);
        assert_eq!(r.text, out, "{text}");
    }
}

#[test]
fn words_after_a_password_word_stay_unless_they_look_like_one() {
    for text in [
        "Your password must contain at least 8 characters and one digit.",
        "Пароль должен быть не короче восьми символов, иначе система его не примет.",
        "Введите пароль ещё раз и нажмите кнопку входа в личный кабинет.",
        "Добрый день! Прошу проверить: api и token budget, secret sauce, password policy, key results.",
        "Пароль должен содержать 8 символов и одну цифру.",
        "I will pass the exam tomorrow and pass on the notes.",
        "This file is password-protected, ask Anna for access.",
    ] {
        assert_eq!(redact(text).text, text);
    }
}

#[test]
fn tokens_glued_to_cyrillic_are_found() {
    for (text, secret, out) in [
        ("ключ sk_live_aPRCYURfFHTHIgCUbiuPWxxZспасибо тебе большое", "sk_live_aPRCYURfFHTHIgCUbiuPWxxZ", "ключ тебе большое"),
        ("бот 8123456789:AAOdGObE9GQdyWYLExQ4DqLBj6T-9MYdt7Qспасибо тебе", "8123456789:AAOdGObE9GQdyWYLExQ4DqLBj6T-9MYdt7Q", "бот тебе"),
        ("Вот токенghp_Ht9fHS33pQhvU168IbgNu92mAysddAV4O9Qrспасибо тебе", "ghp_Ht9fHS33pQhvU168IbgNu92mAysddAV4O9Qr", "Вот тебе"),
        ("ключAKIANNYPHP3WL6NO733Bспасибо тебе большое", "AKIANNYPHP3WL6NO733B", "тебе большое"),
    ] {
        let r = redact(text);
        assert_gone(&r.text, secret, text);
        assert_eq!(r.text, out, "{text}");
    }
}

/// Processor time spent by the calling thread so far. Unlike the wall clock it does not run while the thread waits
/// for a core taken by other programs or other tests, so a time limit on it measures the work of the code alone.
#[cfg(target_os = "linux")]
fn thread_cpu_time() -> std::time::Duration {
    #[repr(C)]
    struct Timespec {
        sec: std::ffi::c_long,
        nsec: std::ffi::c_long,
    }
    unsafe extern "C" {
        fn clock_gettime(clock: std::ffi::c_int, out: *mut Timespec) -> std::ffi::c_int;
    }
    const CLOCK_THREAD_CPUTIME_ID: std::ffi::c_int = 3;
    let mut t = Timespec { sec: 0, nsec: 0 };
    // SAFETY: libc function (std links libc) writing into a local of the layout it expects.
    let rc = unsafe { clock_gettime(CLOCK_THREAD_CPUTIME_ID, &mut t) };
    assert_eq!(rc, 0, "clock_gettime(CLOCK_THREAD_CPUTIME_ID)");
    std::time::Duration::new(t.sec as u64, t.nsec as u32)
}

/// Processor time spent by the calling thread so far (user and kernel), see the Linux variant.
#[cfg(windows)]
fn thread_cpu_time() -> std::time::Duration {
    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> *mut std::ffi::c_void;
        fn GetThreadTimes(thread: *mut std::ffi::c_void, creation: *mut FileTime, exit: *mut FileTime, kernel: *mut FileTime, user: *mut FileTime) -> i32;
    }
    let (mut creation, mut exit, mut kernel, mut user) = (FileTime::default(), FileTime::default(), FileTime::default(), FileTime::default());
    // SAFETY: the pseudo handle of the current thread needs no closing; the four times are locals of the layout
    // Win32 expects.
    let ok = unsafe { GetThreadTimes(GetCurrentThread(), &mut creation, &mut exit, &mut kernel, &mut user) };
    assert_ne!(ok, 0, "GetThreadTimes");
    let ticks = |t: &FileTime| (u64::from(t.high) << 32) | u64::from(t.low);
    // FILETIME counts 100 ns intervals
    std::time::Duration::from_nanos((ticks(&kernel) + ticks(&user)) * 100)
}

#[test]
fn a_hundred_kilobytes_on_one_line_take_well_under_a_second() {
    // the rules are compiled once on first use; that is not the time of one text
    redact("warm up");
    for unit in ["key=AbCdEf123456GhIjKl7890;", "4892880193738497,", "ghp_Ht9fHS33pQhvU168IbgNu92mAysddAV4O9Qr,"] {
        let mut text = String::new();
        while text.len() < 100_000 {
            text.push_str(unit);
        }
        // Processor time, not the wall clock: on a loaded machine the wall clock also counts the time the thread
        // waits for a core, and the limit then fails without any change in the code.
        let (start, wall) = (thread_cpu_time(), std::time::Instant::now());
        let r = redact(&text);
        let (took, wall) = (thread_cpu_time() - start, wall.elapsed());
        assert_eq!(r.text, "", "{unit}: one token, all of it a secret");
        assert!(took < std::time::Duration::from_secs(1), "{unit}: {took:?} of processor time ({wall:?} by the wall clock)");
    }
}

#[test]
fn scope_of_a_site_is_lower_case_without_the_final_dot() {
    assert_eq!(super::scope("chrome.exe", Some("Mail.Google.COM.")), "mail.google.com");
    assert_eq!(super::scope("chrome.exe", Some("")), "chrome");
    assert_eq!(super::scope(r"C:\x\Telegram.exe", None), "telegram");
    let f = Field { domain: Some("Docs.Google.com".into()), ..Field::text("chrome.exe", 1, LONG, "") };
    let s = visit(&mut Recorder::new(), &f, &on(), true).expect("recorded");
    assert_eq!((s.scope.as_str(), s.domain.as_deref()), ("docs.google.com", Some("docs.google.com")));
}
