<div align="center">

English · [Русский](README.ru.md) · [简体中文](README.zh-CN.md)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/media/writepilot-lockup-white.svg">
  <img src="docs/media/writepilot-lockup-dark.svg" alt="WritePilot" width="340">
</picture>

**A background writing assistant for any app on Windows.**<br>
It suggests the rest of your sentence at the caret and rewrites selected text in place.<br>
The model runs on your computer. No account, nothing kept in a cloud.

<a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0-blue" alt="License: GPL-3.0"></a>
<img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0078D4" alt="Windows 10 | 11">
<a href="https://github.com/fixyourplatform/writepilot/releases/latest"><img src="https://img.shields.io/github/v/release/fixyourplatform/writepilot" alt="Latest release"></a>
<a href="https://github.com/fixyourplatform/writepilot/releases"><img src="https://img.shields.io/github/downloads/fixyourplatform/writepilot/total" alt="Downloads"></a>
<a href="https://github.com/fixyourplatform/writepilot/stargazers"><img src="https://img.shields.io/github/stars/fixyourplatform/writepilot" alt="Stars"></a>

<a href="https://github.com/fixyourplatform/writepilot/releases/latest"><img src="https://img.shields.io/badge/Download%20for%20Windows-latest%20version-2ea44f?style=for-the-badge&logo=windows11&logoColor=white" alt="Download for Windows"></a>

[Portable zip](https://github.com/fixyourplatform/writepilot/releases/latest) · [Case study](https://goldenllama.lol/experiments/writepilot/)

<img src="docs/media/caret.gif" alt="A suggestion appears at the caret while typing; Tab accepts it" width="830">

</div>

## Where you already write

Mail, messengers, the browser, editors. WritePilot sits in the tray and works in the field you are typing in, so there
is no copying text into an AI chat and no sending it to a cloud.

| | |
| --- | --- |
| **At the caret** | It suggests the rest of the sentence right at the caret. `Tab` accepts it. |
| **Rewrite, `Ctrl+D`** | Rewrites the selected text in place: another tone, shorter or longer. |
| **Typos and emoji** | Fixes typos, and finds an emoji when you type `:name`. |
| **What is around the field** | Takes in the text visible around the field. It is recognised on the computer and goes nowhere. |
| **Your style, if you want it** | It can adapt to the way you write, from a local encrypted base. Passwords and keys are never stored. |
| **Rules and a count** | Rules of your own for particular apps and sites, and a count of the words it completed and rewrote. |
| **Graphics card or processor** | The model runs on the graphics card, through CUDA or Vulkan, or on the processor. |

## In motion

**Rewrite.** Select text, press `Ctrl+D`, pick what to do with it.

<img src="docs/media/rewrite.gif" alt="Selected text is rewritten in place from the Rewrite window" width="830">

**Typos and emoji.**

<img src="docs/media/typos.gif" alt="A typo is fixed and an emoji is found by its name" width="830">

**Your style.**

<img src="docs/media/style.gif" alt="Suggestions follow the way you write" width="830">

**Settings.**

<img src="docs/media/tabs.gif" alt="A walk through the settings window" width="830">

## Install

1. Download the [installer](https://goldenllama.lol/writepilot/WritePilot-setup-x64.exe) or the
   [portable zip](https://goldenllama.lol/writepilot/WritePilot-portable-x64.zip). Windows 10 or 11, 64-bit.
2. On first run the wizard picks a model for your hardware (Gemma or Qwen, GGUF) and downloads it.
3. Type anywhere. `Tab` accepts a suggestion, `Ctrl+D` opens Rewrite.

The interface is in English, Russian and Simplified Chinese.

## Privacy

- Everything runs on a local model. A cloud model is used only if you set one up yourself.
- What you type is not sent anywhere and is not written to disk, unless you turn on personalization. Then it is kept
  in an encrypted database on this computer; password fields are never recorded.
- The app checks `goldenllama.lol` for new versions. Updates are signed (minisign, Ed25519) and checked before install.
- "Send technical diagnostics" sends the version, errors and component status, kept for 14 days. No text, clipboard
  contents or screenshots.

## How it works

- **Core in Rust** (`crates/`): the keyboard hook, reading the focused field through UI Automation, text replacement,
  suggestion logic.
- **Model** through [llama.cpp](https://github.com/ggml-org/llama.cpp) in a separate worker process: CUDA, then Vulkan,
  then the processor.
- **Suggestion overlay** drawn with DirectComposition, Direct2D and DirectWrite, in the font of the field.
- **Settings and wizard** in C# on WinUI 3 (`ui/`).
- **Storage** in SQLite with SQLCipher; the key is protected by DPAPI.

## Build from source

On Windows, with Rust and the .NET 10 SDK:

```
cargo build --workspace --locked
cargo build --manifest-path app/Cargo.toml --locked
dotnet restore ui/WritePilot.UI.sln --locked-mode -p:Platform=x64
dotnet build ui/WritePilot.UI.sln --no-restore -p:Platform=x64
cargo test -p writepilot-core --locked
```

The first command builds the libraries, the second one `writepilot.exe` (it is a workspace of its own). The engine tests
(`cargo test --workspace`) need llama.cpp libraries, several model files and an NVIDIA card; each failing test names the
variable it wants (`WRITEPILOT_LLAMA_DIR`, `WRITEPILOT_TEST_MODEL`, `WRITEPILOT_GEMMA_MODEL`, `WRITEPILOT_GEMMA3_MODEL`). Packaging into an installer is not part of this repository yet.

## Who made it

Product and decisions by GoldenLlama; implementation by Claude and Codex agents.

## License

WritePilot is licensed under the [GNU General Public License v3.0 or later](LICENSE).
The WritePilot name and the mark are not covered by that license.

## Third-party licenses

| Component | License |
| --- | --- |
| [llama.cpp](https://github.com/ggml-org/llama.cpp) | MIT |
| Rust crates (see `Cargo.lock`) | MIT, Apache-2.0, BSD-3-Clause, ISC, Zlib, Unicode-3.0; `spellbook` — MPL-2.0; `webpki-roots` — CDLA-Permissive-2.0 |
| Windows App SDK, Windows Community Toolkit | MIT |
| [Fluent UI System Icons](https://github.com/microsoft/fluentui-system-icons) | MIT |
| Inter, Lato, Roboto, Open Sans, Nunito, Nunito Sans, Source Sans 3, JetBrains Mono, Source Code Pro | SIL Open Font License 1.1 |
| Hunspell dictionaries `en_US` (SCOWL, Kevin Atkinson) and `ru_RU` (Alexander Lebedev) | SCOWL and BSD-style licenses, texts in `crates/core/dict/` |
| [FrequencyWords](https://github.com/hermitdave/FrequencyWords) word lists (Hermit Dave) | CC BY-SA 4.0 |
| Emoji names and keywords from Unicode CLDR | Unicode License v3 |
| Secret-detection rules from [gitleaks](https://github.com/gitleaks/gitleaks) | MIT |
| NSIS installer | zlib/libpng |
| Models (Gemma, Qwen) | Downloaded by the app, not shipped; each under its own terms |
