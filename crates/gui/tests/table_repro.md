Синтетический фикстур: повторяет структуру реальной заметки-сводки (заголовки, две таблицы с длинными ячейками, буллеты), содержимое вымышленное.

## Скиллы (7 штук)

**Глобальные** (`~/.simple-coding-agent/skills/`) — машинные, действуют в любом проекте:
| Скилл | О чём |
|---|---|
| `multi-axis-code-review` | Многоосевой обзор перед мержем (свой/чужой/агентный код) |
| `windows-dpi-screenshot-driver` | Скриншоты и клики по Windows-приложениям на высоком DPI: захват и координаты врут, нужен `SetProcessDpiAwarenessContext(-4)` + проверка foreground по pid |
| `network-device-recovery` | «Интернет пропал» = сбой у сетевой карты → перезапуск устройства вместо перезагрузки |
| `peripheral-battery-readout` | Можно ли вообще прочитать батарею периферии и где реальный источник |

**Проектные** (`.simple-coding-agent/skills/` в этом репо, версионируются):
| Скилл | О чём |
|---|---|
| `clipboard-image-paste` | Вставка картинок из буфера и рендер data-URI (egui-winit съедает Ctrl+V, не было data: лоадера) |
| `inline-code-metrics` | Дрейф baseline у inline-code в egui_commonmark + курсор-указатель на кнопках |
| `panel-width-inflation` | Resizable-панель «раздувается» каждый кадр, если внутри виджет с `desired_width(INFINITY)` |

## Память

**Глобальная** (`~/.simple-coding-agent/MEMORY.md`, 14 строк) — 4 буллета:
- сеть: при первой же ошибке сети ретраить через локальный прокси (HTTP и SOCKS)
- общаться на языке пользователя
- экран с высоким DPI → любой скриншот/клик-драйвер обязан ставить DPI-awareness и проверять foreground по pid
- переключатель раскладки стартует из Startup → winit/eframe-приложение должно сразу отвечать на `WM_INPUTLANGCHANGEREQUEST`, иначе дедлок при 0% CPU

**Проектная** (`MEMORY.md`, 56 строк) — основные блоки:
- **Build/verify**: workspace = `crates/core` (harness-core) + `crates/gui` (пакет **simple-coding-agent**); планка — `cargo test --workspace` зелёный и 0 warning'ов clippy; мок LLM на локальном порту; живая модель — локальный сервер; data dir `~/.simple-coding-agent/`
- **GUI-верификация**: истина = headless `ctx.run_ui` тесты; скриншоты врут (wgpu клиентская область — белый/чёрный из-за MPO); в приложении есть `SCA_SHOT=path`; egui `resp.rect` в логических координатах; в репо патченный winit 0.30 под переключателем раскладки (upstream-фикс только на master)
- **Fonts (решено, не перемешивать)**: весь UI на одном запечённом Iosevka Regular, всё ≥ U+2600 держаться от него подальше, emoji → DejaVu subset + SystemFontProvider; в egui 0.37 bold = только цвет, italic = shear тесселлятора; есть baseline-probe тест на nudge=0
- **Pitfall**: `eval commit` портит partial hunks после внешнего whole-file rewrite (EOL-нормализация) — смотреть `git diff --numstat`, лечится `reset --soft` + обычным `git add/commit`