# gitleaks rules

`gitleaks.toml` is the default configuration of [gitleaks](https://github.com/gitleaks/gitleaks) v8.30.1
(`config/gitleaks.toml` at tag `v8.30.1`), copied unchanged. `LICENSE` is the gitleaks license (MIT, Copyright (c)
2019 Zachary Rice).

`crates/core/src/personal/secrets.rs` reads it with `include_str!` and applies its rules to the text of a field
before anything is recorded for personalization. How the semantics of gitleaks are carried over and
what is left out is written at the top of that file.

To update: replace `gitleaks.toml` with the file of a newer tag, change the version here and run
`cargo test -p writepilot-core personal::secrets` (the test lists every rule that does not compile).
