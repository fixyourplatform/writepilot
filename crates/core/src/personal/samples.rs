//! Made-up secrets in real formats, written inside ordinary Russian and English prose, for the tests of the secret
//! filter here and in other crates (the store's end-to-end test). None contains a word of the gitleaks allowlists or
//! stopwords («EXAMPLE» would let the AWS rule pass). Not part of the product's behaviour.

pub const PEM: &str = "-----BEGIN RSA PRIVATE KEY-----\n\
mOdJMuBBHFXH0xc4zlTaDg70938oGfjLbCAyS6UUstSv+epjdC0b0AraPNL2CCin\n\
4I/DsKnY1VkA2szbFQVCTdxSBdrkU4x+uYz7s1xlYsULP5oaWpp9dBdMccZJWLmc\n\
DBQdUe8/JyPlASwb3o/Oh2YIH6Pm1aTGKLV8q6gjeAGJtox+zDeM5VLZe+WXB1d1\n\
-----END RSA PRIVATE KEY-----";

/// (what, secret as written, the part that must not survive, gitleaks itself catches it)
pub fn corpus() -> Vec<(&'static str, &'static str, &'static str, bool)> {
    vec![
        ("aws", "AKIANNYPHP3WL6NO733B", "AKIANNYPHP3WL6NO733B", true),
        ("github ghp", "ghp_Ht9fHS33pQhvU168IbgNu92mAysddAV4O9Qr", "ghp_Ht9fHS33pQhvU168IbgNu92mAysddAV4O9Qr", true),
        ("github gho", "gho_kBemQQJ2YevMAqosoT5PiO6ahJIpMEDE5PcB", "gho_kBemQQJ2YevMAqosoT5PiO6ahJIpMEDE5PcB", true),
        (
            "github fine-grained",
            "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",
            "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",
            true,
        ),
        ("gitlab", "glpat--KTSPsf9Nueo_Vz6812R", "glpat--KTSPsf9Nueo_Vz6812R", true),
        ("slack", "xoxb-549584854290-5548316977133-46AKDdFQdjJikE7aD4vk3WEa", "xoxb-549584854290-5548316977133-46AKDdFQdjJikE7aD4vk3WEa", true),
        ("stripe", "sk_live_aPRCYURfFHTHIgCUbiuPWxxZ", "sk_live_aPRCYURfFHTHIgCUbiuPWxxZ", true),
        (
            "openai",
            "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",
            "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",
            true,
        ),
        (
            "anthropic",
            "sk-ant-api03-W5p6XzF4yhIbHVBReBYrbnUFCPlQyLR3bQ8gYfC_ibrGIgdMQtgS55AftQ9eBFnpoFdlCySlpCiEnjrwB0BhMlK4nLNIeAA",
            "sk-ant-api03-W5p6XzF4yhIbHVBReBYrbnUFCPlQyLR3bQ8gYfC_ibrGIgdMQtgS55AftQ9eBFnpoFdlCySlpCiEnjrwB0BhMlK4nLNIeAA",
            true,
        ),
        ("google", "AIzaHFZ0b0cj0kmJ7ZM2ktUM_8FjuYOBftUZMNQ", "AIzaHFZ0b0cj0kmJ7ZM2ktUM_8FjuYOBftUZMNQ", true),
        ("telegram", "8123456789:AAOdGObE9GQdyWYLExQ4DqLBj6T-9MYdt7Q", "8123456789:AAOdGObE9GQdyWYLExQ4DqLBj6T-9MYdt7Q", false),
        ("npm", "npm_luxqfozt8azk6mke40iwdjgxt0bn9fo8kn26", "npm_luxqfozt8azk6mke40iwdjgxt0bn9fo8kn26", true),
        (
            "jwt",
            "eyJhbGciOiAiSFMyNTYiLCAidHlwIjogIkpXVCJ9.eyJzdWIiOiAiNzczMSIsICJuYW1lIjogIkl2YW4gUGV0cm92IiwgImlhdCI6IDE3NjI5MDAwMDB9.OX1A2_lPKR3V9yN7fc4XiGS8toNo1FgdvP7kkDlYTyz",
            "eyJhbGciOiAiSFMyNTYiLCAidHlwIjogIkpXVCJ9.eyJzdWIiOiAiNzczMSIsICJuYW1lIjogIkl2YW4gUGV0cm92IiwgImlhdCI6IDE3NjI5MDAwMDB9.OX1A2_lPKR3V9yN7fc4XiGS8toNo1FgdvP7kkDlYTyz",
            true,
        ),
        ("pem", PEM, PEM, true),
        ("url with login", "https://ivan:S3cretPass@ftp.files-host.org/backup", "ivan:S3cretPass", false),
        ("visa", "4892 8801 9373 8497", "4892 8801 9373 8497", false),
        ("mastercard", "5047-0881-0112-6570", "5047-0881-0112-6570", false),
        ("amex", "3712 910873 55570", "3712 910873 55570", false),
        ("mir", "2200 7569 7945 2647", "2200 7569 7945 2647", false),
        ("visa without spaces", "4892880193738497", "4892880193738497", false),
    ]
}

/// Prose passwords: (the text, the password in it).
pub const PROSE: &[(&str, &str)] = &[
    ("Напоминаю, пароль: Qwerty123, не забудь его завтра на встрече.", "Qwerty123"),
    ("Если что, мой пароль qwerty и логин ivan, заходи когда удобно.", "qwerty"),
    ("Пароль от почты: Zx81!kq_ и больше никому его не говори.", "Zx81!kq_"),
    ("Пароль — это Sunflower2024, поменяю его на следующей неделе.", "Sunflower2024"),
    ("For the record, the password is hunter2 and it works fine for now.", "hunter2"),
    ("Use pwd=Tr0ub4dor&3 when the console asks for it, then log out.", "Tr0ub4dor&3"),
    ("My PIN 7351 is the same as before, please do not share it.", "7351"),
    ("Пин-код 4821, карту оставлю на столе у входа в кабинет.", "4821"),
    ("The CVV 913 is on the back of the card next to the signature.", "913"),
];

/// Every piece of `secret` of `n` characters (all of it if shorter).
pub fn pieces(secret: &str, n: usize) -> Vec<String> {
    let chars: Vec<char> = secret.chars().collect();
    if chars.len() <= n {
        return vec![secret.to_string()];
    }
    chars.windows(n).map(|w| w.iter().collect()).collect()
}

pub fn assert_gone(out: &str, secret: &str, what: &str) {
    for p in pieces(secret, 6) {
        assert!(!out.contains(&p), "{what}: {p:?} of the secret is still in {out:?}");
    }
}

pub fn phrases(secret: &str) -> [String; 2] {
    [
        format!("Держи данные для сервера: {secret}, только никому не показывай, ладно?"),
        format!("Here is what you asked for ({secret}). Please store it somewhere safe today."),
    ]
}
