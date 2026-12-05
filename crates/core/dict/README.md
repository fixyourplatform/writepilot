# Словари для проверки опечаток

Файлы лежат без изменений, как в источниках. Встраиваются в программу (`crates/core/src/typo.rs`).

| Файлы | Источник | Лицензия |
| --- | --- | --- |
| `en_US.aff`, `en_US.dic` | LibreOffice dictionaries, `en/` (SCOWL, Kevin Atkinson), https://github.com/LibreOffice/dictionaries | разрешение SCOWL и BSD-лицензия Ispell (Geoff Kuenning), полный текст — `README_en_US.txt` |
| `ru_RU.aff`, `ru_RU.dic` | LibreOffice dictionaries, `ru_RU/` (Alexander I. Lebedev; строка `TRY` — Laszlo Nemeth, 2012) | лицензия в стиле BSD, полный текст — `README_ru_RU.txt` |
| `en_50k.txt`, `ru_50k.txt` | FrequencyWords, Hermit Dave, списки 2018 по OpenSubtitles 2018, https://github.com/hermitdave/FrequencyWords (`content/2018/`) | содержимое — CC-BY-SA 4.0 (https://creativecommons.org/licenses/by-sa/4.0/), код проекта — MIT |

Формат частотного списка: строка `слово число_вхождений`, по убыванию частоты.

## Эмодзи по смыслу слова

| Файлы | Источник | Лицензия |
| --- | --- | --- |
| `emoji_ru.txt`, `emoji_en.txt` | Unicode CLDR, `common/annotations/ru.xml` и `en.xml` (https://github.com/unicode-org/cldr), получено 2026-11-20; таблицы собраны из этих файлов | Unicode License v3 (`SPDX-License-Identifier: Unicode-3.0`), https://www.unicode.org/license.txt |

Формат: строка `эмодзи<TAB>имя<TAB>ключевые слова через |`, строчные, «ё» как «е», порядок файла CLDR.
