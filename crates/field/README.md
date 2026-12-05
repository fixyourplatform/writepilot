# writepilot-field

`writepilot-field` — Windows-слой только для чтения состояния поля с клавиатурным фокусом. На Linux публичные типы и чистые функции собираются, а чтение возвращает отсутствие снимка.

## API и потоки

```rust
let (reader, readings) = writepilot_field::FieldReader::start();
reader.set_compatibility(vec!["LegacyEditor.exe".into()]); // optional per-app fallback list
reader.read_now();
reader.read_after_key();
while let Ok(reading) = readings.recv() { /* передать снимок логике */ }
// Drop(reader) просит рабочий поток завершиться.
```

Рабочий поток инициализирует COM MTA, ставит WinEventHook на foreground/focus и обслуживает команды. `read_after_key` назначает чтения на 25 и 100 мс от клавиши. Каждый снимок имеет возрастающий `seq`; снимок отбрасывается, если foreground или focus изменились во время чтения. Таймауты UIA connection и transaction установлены в 2 секунды; сообщения IME и Chromium ограничены 200 мс.

## Устройство снимка

- UIA `TextPattern` даёт текст до/после каретки, выделение, `IsPassword`, `RuntimeId`, прямоугольник элемента, атрибуты шрифта и поддержку `ValuePattern`. Диапазоны поля ограничиваются через `RangeFromChild`, а длина текста считается в единицах UTF-16, как UIA offsets. `GetSelection` служит запасным источником каретки, если `TextPattern2.GetCaretRange` недоступен. `TextEditPattern.GetActiveComposition` имеет приоритет; при отсутствии паттерна активная или неизвестная IME считается составным вводом.
- Дополнительная UIA-геометрия может вернуть визуальную строку каретки, текст от начала строки до каретки и шаг между строками; всё читается только после проверки `IsPassword == false`. Ошибки дополнительных вызовов оставляют соответствующие поля пустыми.
- Статус IME читается через `ImmGetDefaultIMEWnd` и `SendMessageTimeout(WM_IME_CONTROL, IMC_GETOPENSTATUS)` с тайм-аутом 200 мс. HKL считается IME-раскладкой только при маске старшего слова `0xE000`; неизвестный ответ блокирует подсказки как возможный составной ввод.
- Placeholder VS Code «The editor is not accessible…» не считается текстом поля; `accessibility_setup_needed` указывает включить поддержку доступности редактора.
- При Chromium `Chrome_RenderWidgetHostHWND` один раз отправляется `WM_GETOBJECT` с `UiaRootObjectId` на текущий фокусный HWND.
- UIA `TextChanged` и `TextSelectionChanged` подписываются на текущий UIA элемент; при смене элемента подписки старого UIA automation снимаются. Также стоят WinEvent hooks вне процесса на смену foreground и focus.
- Если UIA не дал каретку, координаты пробуются через MSAA в отдельном COM-потоке с дедлайном 250 мс, затем через `GetGUIThreadInfo`; координата принимается только внутри прямоугольника элемента. Без достоверного прямоугольника поле остаётся без координат. `FieldReader::set_compatibility(Vec<String>)` принимает имена приложений с `.exe`; для них границы элемента и текст при отсутствии UIA читаются через MSAA, `get_accValue` отклоняется при защищённом или неизвестном MSAA-состоянии, а чтение помечается `Level::Msaa`. Передача списка из настроек выполняется вызывающей стороной.
- `access.restore_selection` описывает лишь проверяемую возможность клонировать UIA-диапазон и сравнить концы. Чтение не вызывает `Select`, `SetValue` или ввод.
- RuntimeId хешируется FNV-1a 64 с фиксированным seed; reader передаёт до 16000 Unicode scalar values до каретки и 1000 после. Окно запроса выбирает `core`.

UIA/MSAA межпроцессные вызовы зависят от поставщика доступности. UIA connection и transaction таймауты запрошены у `IUIAutomation2`; MSAA вызов ограничен отдельным потоком на 250 мс, после дедлайна его результат не используется. На Linux и в этой среде нельзя проверить поведение на реальном Windows desktop.
