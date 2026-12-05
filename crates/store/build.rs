//! Builds SQLCipher 4.20 with its libtomcrypt provider statically.
//!
//! The SQLCipher amalgamation and every libtomcrypt file come from `sqlcipher-src`. Both halves get the same
//! `LTC_*` configuration: libtomcrypt's structs (prng_state, cipher and hash descriptors) change layout with it.

use std::env;

/// libtomcrypt configuration shared by SQLCipher and libtomcrypt. It is the set `sqlite-wasm-rs` 0.6 builds
/// SQLCipher's libtomcrypt provider with (AES-CBC, SHA-1/256/512, HMAC, PBKDF2, Fortuna), without its WebAssembly
/// clock and entropy shims: natively `rng_get_bytes` reads the OS generator (`/dev/urandom`; on Windows
/// `CryptGenRandom`).
const LTC_DEFINES: &[(&str, Option<&str>)] = &[
    ("LTC_NOTHING", None),
    ("LTC_RIJNDAEL", None),
    ("LTC_CBC_MODE", None),
    ("LTC_SHA1", None),
    ("LTC_SHA256", None),
    ("LTC_SHA512", None),
    ("LTC_HASH_HELPERS", None),
    ("LTC_HMAC", None),
    ("LTC_FORTUNA", None),
    ("LTC_PKCS_5", None),
    ("LTC_RNG_GET_BYTES", None),
    ("LTC_DEVRANDOM", None),
    ("LTC_TRY_URANDOM_FIRST", None),
    ("LTC_NO_TEST", None),
    ("LTC_NO_ASM", None),
    ("LTC_NO_MATH", None),
    ("LTC_CLEAN_STACK", None),
    // A bad argument returns CRYPT_INVALID_ARG instead of calling abort().
    ("ARGTYPE", Some("4")),
];

/// SQLite and SQLCipher switches.
const SQLITE_DEFINES: &[(&str, Option<&str>)] = &[
    ("SQLITE_HAS_CODEC", None),
    ("SQLCIPHER_CRYPTO_LIBTOMCRYPT", None),
    // SQLCipher 4.20 refuses to build without its init and shutdown hooks.
    ("SQLITE_EXTRA_INIT", Some("sqlcipher_extra_init")),
    ("SQLITE_EXTRA_SHUTDOWN", Some("sqlcipher_extra_shutdown")),
    // Temporary tables and indices only in memory, never in an unencrypted temp file.
    ("SQLITE_TEMP_STORE", Some("3")),
    ("SQLITE_THREADSAFE", Some("1")),
    ("SQLITE_ENABLE_API_ARMOR", None),
    // No extension loading: nothing outside this crate runs inside the database.
    ("SQLITE_OMIT_LOAD_EXTENSION", None),
    // Double-quoted strings are identifiers only.
    ("SQLITE_DQS", Some("0")),
    // sqlite_dbpage: the tests read decrypted pages to check that deleted text is really gone.
    ("SQLITE_ENABLE_DBPAGE_VTAB", None),
    // No log target unless one is set with PRAGMA cipher_log: a background app has no console to write to.
    ("SQLCIPHER_OMIT_DEFAULT_LOGGING", None),
    ("HAVE_STDINT_H", Some("1")),
];

fn main() {
    let dir = sqlcipher_src::source_dir();
    let tomcrypt = dir.join(sqlcipher_src::LIBTOMCRYPT_INCLUDE_DIR);
    let windows = env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows");
    let msvc = env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "msvc");

    println!("cargo:rerun-if-changed=build.rs");

    // SQLCipher first: a static library has to precede the one it calls for GNU ld.
    let mut sqlite = cc::Build::new();
    sqlite
        .include(dir)
        .include(&tomcrypt)
        .warnings(false)
        .file(dir.join(sqlcipher_src::SOURCE_FILE));
    for (name, value) in LTC_DEFINES.iter().chain(SQLITE_DEFINES) {
        sqlite.define(name, *value);
    }
    if windows {
        // The library is linked into an executable, not built as its own DLL: no DllMain from SQLCipher.
        sqlite.define("SQLCIPHER_OMIT_DLLMAIN", None);
    } else {
        sqlite
            .define("HAVE_USLEEP", Some("1"))
            .define("HAVE_LOCALTIME_R", Some("1"));
    }
    if msvc {
        sqlite.define("_CRT_SECURE_NO_WARNINGS", None);
    }
    sqlite.compile("writepilot_sqlcipher");

    let mut ltc = cc::Build::new();
    ltc.include(&tomcrypt)
        .warnings(false)
        .define("LTC_SOURCE", None);
    for (name, value) in LTC_DEFINES {
        ltc.define(name, *value);
    }
    if msvc {
        // libtomcrypt's file helpers and the /dev/urandom path use fopen.
        ltc.define("_CRT_SECURE_NO_WARNINGS", None);
    }
    ltc.files(
        sqlcipher_src::LIBTOMCRYPT_SOURCES
            .iter()
            .map(|s| dir.join(s)),
    );
    ltc.compile("writepilot_ltc");

    // libtomcrypt reads the OS generator with CryptAcquireContext and CryptGenRandom.
    if windows {
        println!("cargo:rustc-link-lib=advapi32");
    }
}
