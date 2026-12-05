<div align="center">

[English](README.md) · Русский · [简体中文](README.zh-CN.md)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/media/writepilot-lockup-white.svg">
  <img src="docs/media/writepilot-lockup-dark.svg" alt="WritePilot" width="340">
</picture>

**Фоновый помощник для письма в любом приложении Windows.**<br>
Подсказывает продолжение фразы прямо у каретки и переписывает выделенный текст на месте.<br>
Модель работает на вашем компьютере. Без учётной записи, в облаке ничего не хранится.

<a href="LICENSE"><img src="https://img.shields.io/badge/license-GPL--3.0-blue" alt="License: GPL-3.0"></a>
<img src="https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0078D4" alt="Windows 10 | 11">
<a href="https://github.com/fixyourplatform/writepilot/releases/latest"><img src="https://img.shields.io/github/v/release/fixyourplatform/writepilot" alt="Latest release"></a>
<a href="https://github.com/fixyourplatform/writepilot/releases"><img src="https://img.shields.io/github/downloads/fixyourplatform/writepilot/total" alt="Downloads"></a>
<a href="https://github.com/fixyourplatform/writepilot/stargazers"><img src="https://img.shields.io/github/stars/fixyourplatform/writepilot" alt="Stars"></a>

<a href="https://github.com/fixyourplatform/writepilot/releases/latest"><img src="https://img.shields.io/badge/%D0%A1%D0%BA%D0%B0%D1%87%D0%B0%D1%82%D1%8C%20%D0%B4%D0%BB%D1%8F%20Windows-%D0%BF%D0%BE%D1%81%D0%BB%D0%B5%D0%B4%D0%BD%D1%8F%D1%8F%20%D0%B2%D0%B5%D1%80%D1%81%D0%B8%D1%8F-2ea44f?style=for-the-badge&logo=windows11&logoColor=white" alt="Скачать для Windows"></a>

[Переносная версия](https://github.com/fixyourplatform/writepilot/releases/latest) · [О проекте](https://goldenllama.lol/experiments/writepilot/)

<img src="docs/media/caret.gif" alt="Во время набора у каретки появляется подсказка, Tab её принимает" width="830">

</div>

## Там, где вы уже пишете

Почта, мессенджеры, браузер, редакторы. WritePilot живёт в трее и работает в том поле, где вы набираете текст: его не
нужно копировать в чат с ИИ и отправлять в облако.

| | |
| --- | --- |
| **У каретки** | Подсказывает продолжение фразы прямо у каретки. `Tab` принимает подсказку. |
| **Rewrite, `Ctrl+D`** | Переписывает выделенный текст на месте: другой тон, короче или длиннее. |
| **Опечатки и эмодзи** | Исправляет опечатки и находит эмодзи, когда вы набираете `:название`. |
| **Что вокруг поля** | Учитывает текст, видимый рядом с полем. Он распознаётся на компьютере и никуда не уходит. |
| **Ваш стиль, если хотите** | Может подстраиваться под то, как вы пишете, по локальной зашифрованной базе. Пароли и ключи не сохраняются никогда. |
| **Правила и счётчик** | Свои правила для отдельных приложений и сайтов и счёт слов, которые он дописал и переписал. |
| **Видеокарта или процессор** | Модель работает на видеокарте, через CUDA или Vulkan, либо на процессоре. |

## В движении

**Rewrite.** Выделите текст, нажмите `Ctrl+D`, выберите, что с ним сделать.

<img src="docs/media/rewrite.gif" alt="Выделенный текст переписывается на месте из окна Rewrite" width="830">

**Опечатки и эмодзи.**

<img src="docs/media/typos.gif" alt="Опечатка исправлена, эмодзи найден по названию" width="830">

**Ваш стиль.**

<img src="docs/media/style.gif" alt="Подсказки следуют вашей манере письма" width="830">

**Настройки.**

<img src="docs/media/tabs.gif" alt="Обзор окна настроек" width="830">

## Установка

1. Скачайте [установщик](https://goldenllama.lol/writepilot/WritePilot-setup-x64.exe) или
   [переносную версию](https://goldenllama.lol/writepilot/WritePilot-portable-x64.zip). Windows 10 или 11, 64-разрядная.
2. При первом запуске мастер подберёт модель под ваше железо (Gemma или Qwen, GGUF) и скачает её.
3. Пишите где угодно. `Tab` принимает подсказку, `Ctrl+D` открывает Rewrite.

Интерфейс — на английском, русском и упрощённом китайском.

## Приватность

- Всё работает на локальной модели. Облачная модель используется, только если вы сами её настроите.
- То, что вы набираете, никуда не отправляется и не пишется на диск, пока вы не включите персонализацию. Тогда текст
  хранится в зашифрованной базе на этом компьютере; поля паролей не записываются никогда.
- Приложение проверяет новые версии на `goldenllama.lol`. Обновления подписаны (minisign, Ed25519), подпись проверяется
  до установки.
- «Send technical diagnostics» отправляет версию, ошибки и состояние компонентов, хранятся 14 дней. Без текста,
  содержимого буфера обмена и снимков экрана.

## Как это устроено

- **Ядро на Rust** (`crates/`): перехват клавиатуры, чтение поля в фокусе через UI Automation, замена текста, логика
  подсказок.
- **Модель** через [llama.cpp](https://github.com/ggml-org/llama.cpp) в отдельном рабочем процессе: CUDA, затем Vulkan,
  затем процессор.
- **Окно подсказки** рисуется на DirectComposition, Direct2D и DirectWrite, шрифтом самого поля.
- **Настройки и мастер** — C#, WinUI 3 (`ui/`).
- **Хранилище** — SQLite с SQLCipher; ключ защищён DPAPI.

## Сборка из исходников

На Windows, с Rust и .NET 10 SDK:

```
cargo build --workspace --locked
cargo build --manifest-path app/Cargo.toml --locked
dotnet restore ui/WritePilot.UI.sln --locked-mode -p:Platform=x64
dotnet build ui/WritePilot.UI.sln --no-restore -p:Platform=x64
cargo test -p writepilot-core --locked
```

Первая команда собирает библиотеки, вторая — `writepilot.exe` (это отдельное рабочее пространство). Тестам движка
(`cargo test --workspace`) нужны библиотеки llama.cpp, несколько файлов моделей и видеокарта NVIDIA; упавший тест называет
переменную, которой ему не хватает (`WRITEPILOT_LLAMA_DIR`, `WRITEPILOT_TEST_MODEL`, `WRITEPILOT_GEMMA_MODEL`,
`WRITEPILOT_GEMMA3_MODEL`). Сборки установщика в этом репозитории пока нет.

## Кто сделал

Продукт и решения — GoldenLlama; реализация — агенты Claude и Codex.

## Лицензия

WritePilot распространяется по лицензии [GNU General Public License версии 3.0 или более поздней](LICENSE).
Название WritePilot и знак этой лицензией не покрываются.

## Лицензии сторонних компонентов

| Компонент | Лицензия |
| --- | --- |
| [llama.cpp](https://github.com/ggml-org/llama.cpp) | MIT |
| Крейты Rust (см. `Cargo.lock`) | MIT, Apache-2.0, BSD-3-Clause, ISC, Zlib, Unicode-3.0; `spellbook` — MPL-2.0; `webpki-roots` — CDLA-Permissive-2.0 |
| Windows App SDK, Windows Community Toolkit | MIT |
| [Fluent UI System Icons](https://github.com/microsoft/fluentui-system-icons) | MIT |
| Inter, Lato, Roboto, Open Sans, Nunito, Nunito Sans, Source Sans 3, JetBrains Mono, Source Code Pro | SIL Open Font License 1.1 |
| Словари Hunspell `en_US` (SCOWL, Kevin Atkinson) и `ru_RU` (Александр Лебедев) | SCOWL и лицензии в стиле BSD, тексты в `crates/core/dict/` |
| Частотные списки [FrequencyWords](https://github.com/hermitdave/FrequencyWords) (Hermit Dave) | CC BY-SA 4.0 |
| Названия и ключевые слова эмодзи из Unicode CLDR | Unicode License v3 |
| Правила поиска секретов из [gitleaks](https://github.com/gitleaks/gitleaks) | MIT |
| Установщик NSIS | zlib/libpng |
| Модели (Gemma, Qwen) | Скачиваются приложением, в поставку не входят; у каждой свои условия |
