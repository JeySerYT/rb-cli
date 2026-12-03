<p align="center">
  <img src="assets/logo.svg" width="88" alt="ReformBoss Catalog">
</p>

# ReformBoss Catalog

[![tests](https://github.com/JeySerYT/rb-tui/actions/workflows/tests.yml/badge.svg)](https://github.com/JeySerYT/rb-tui/actions/workflows/tests.yml)
[![release](https://img.shields.io/github/v/release/JeySerYT/rb-tui?include_prereleases&label=release)](https://github.com/JeySerYT/rb-tui/releases)
[![python](https://img.shields.io/badge/python-3.10%2B-blue)](pyproject.toml)
[![license](https://img.shields.io/github/license/JeySerYT/rb-tui)](LICENSE)

CLI и локальный дашборд для каталога моделей ReformBoss.

`rb-tui` сверяет каталог моделей ReformBoss с `opencode.json`, бережно проверяет
доступность моделей, собирает TTFT/TTS/TPS, показывает аномалии и отдаёт всё
это в терминале и в локальном веб-дашборде. Работает как standalone-бинарник
на Linux, macOS и Windows — Python не нужен.

## Содержание

- [Возможности](#возможности)
- [Установка](#установка)
- [Быстрый старт](#быстрый-старт)
- [Команды](#команды)
- [Конфигурация](#конфигурация)
- [Дашборд](#дашборд)
- [Бережное тестирование](#бережное-тестирование)
- [Отчёты об ошибках](#отчёты-об-ошибках)
- [Обновление](#обновление)
- [Разработка](#разработка)
- [Лицензия](#лицензия)

## Возможности

- Сверка каталога с конфигом и безопасная правка `providers.reformboss.models`.
- Каталог из локального кеша iishko-ide - без API-ключа, сети и запросов,
  которые шлюз может принять за опрос каталога.
- Экспорт каталога в готовые фрагменты конфигов: OpenCode, Claude Code,
  Codex CLI, Cursor, Cline, Roo Code, Kilo Code, Continue и aider.
- Проверки с бюджетом, ротацией и cooldown — без массового опроса API.
- TTFT, TTS, TPS, success rate, health score и история в JSONL.
- Аномалии: скачки задержек, падение TPS, смена `system_fingerprint`.
- Desktop-уведомления и сводки в Slack, Discord или generic webhook.
- Локальный дашборд с поиском, фильтрами, карточкой модели и экспортом.
- Standalone-бинарники и самообновление из GitHub Releases.
- Отчёт о падении с готовой формой Issue — без токена в бинарнике.

## Установка

### Одной командой

**Linux и macOS:**

```bash
curl -fsSL https://raw.githubusercontent.com/JeySerYT/rb-tui/main/install.sh | sh
```

**Windows (PowerShell):**

```powershell
irm https://raw.githubusercontent.com/JeySerYT/rb-tui/main/install.ps1 | iex
```

Установщики скачивают бинарник, проверяют sha256 (`sha256sum` или
`shasum -a 256`) и добавляют его в `PATH`. Каталог можно переопределить через
`RB_TUI_INSTALL_DIR`, версию – через `RB_TUI_VERSION`, репозиторий – через
`RB_TUI_REPO`. С `RB_TUI_SETUP=1` установщик сразу запускает `rb-tui --setup`:
ключ и конфиги агентов готовы за одну команду.

### Вручную

Со страницы [Releases](https://github.com/JeySerYT/rb-tui/releases) скачивается
архив под систему:

| Платформа | Архив |
|---|---|
| Linux x86_64 | `rb-tui-linux-x86_64.tar.gz` |
| Linux ARM64 | `rb-tui-linux-arm64.tar.gz` |
| macOS Apple Silicon | `rb-tui-darwin-arm64.tar.gz` |
| macOS Intel | `rb-tui-darwin-x86_64.tar.gz` |
| Windows x86_64 | `rb-tui-windows-x86_64.zip` |

Windows на ARM64 использует `windows-x86_64.zip` через эмуляцию x64.
Распаковать и положить `rb-tui` (или `rb-tui.exe`) в каталог из `PATH`.

macOS-архивы могут появиться позже Linux и Windows: hosted-раннер macOS иногда
не выделяют. Если архива под Apple Silicon в релизе нет, `install.sh` ставит
сборку под Intel и запускает её через Rosetta (`softwareupdate
--install-rosetta`, если Rosetta ещё не установлена).

### Из исходников

```bash
git clone https://github.com/JeySerYT/rb-tui
cd rb-tui
pip install -e .
```

> [!NOTE]
> Бинарники не подписаны. Windows может показать SmartScreen — «Подробнее» →
> «Выполнить в любом случае»; установщик снимает Mark-of-the-Web сам.
> Архив для macOS, скачанный вручную, получает карантин:
> `xattr -d com.apple.quarantine ./rb-tui`. Установка через `curl | sh`
> и `irm | iex` карантин не ставит.

## Быстрый старт

```bash
rb-tui --setup         # за один шаг: ключ + конфиги установленных агентов
rb-tui                 # интерактивный режим
rb-tui --report        # что в каталоге и конфиге
rb-tui --test          # проверить порцию моделей
rb-tui --top 10        # топ по TTFT
rb-tui --serve         # дашборд на http://127.0.0.1:9090
rb-tui --source ide --catalog-json            # каталог из кеша iishko-ide
rb-tui --source ide --export-agent all --export-path ./agent-configs
```

### Настройка без ручной возни

`rb-tui --setup` делает всю рутину за нового пользователя: берёт ключ,
проверяет его запросом каталога и прописывает провайдера `reformboss` тем
агентам, что стоят на машине. После этого сам `rb-tui` работает без
переменных окружения.

```bash
rb-tui --setup                  # ключ спросит только если не нашёл
rb-tui --setup --agent all      # все поддерживаемые агенты
rb-tui --setup --dry-run        # показать план, ничего не записывать
rb-tui --doctor                 # проверить ключ, каталог и конфиги агентов
```

Ключ берётся по порядку: `--key`, конфиг OpenCode, переменные
`REFORMBOSS_API_KEY` / `IISHKO_API_KEY` / `REFORMBOSS_DIRECT_API_KEY`,
ключ из прошлого `--setup`, и только потом спрашивается вручную. Ключ
сохраняется в кеш rb-tui (`%LOCALAPPDATA%\rb-tui\key.txt` на Windows,
`~/.config/reformboss-tui/key.txt` на остальных) с правами `0600` там, где ОС
это позволяет.

Правки не вслепую: провайдер вставляется в существующий JSON/JSONC/TOML,
рядом появляется копия `<файл>.bak-<время>`, а результат заново разбирается
перед записью. Если разбор не прошёл, файл остаётся нетронутым.

| Агент | Что пишет `--setup` |
|---|---|
| OpenCode | `provider.reformboss` в глобальный конфиг; устаревшие `model` / `small_model` перевешиваются на живую модель |
| Claude Code | `env` в `~/.claude/settings.json` |
| Codex CLI | `~/.codex/config.toml`, создаёт или дописывает таблицы провайдера |
| Continue | `~/.continue/config.yaml`, если файла нет, иначе фрагмент |
| aider | `~/.aider.conf.yml`, если файла нет, иначе фрагмент |
| Cline / Roo / Kilo / Cursor | готовый фрагмент в кеше rb-tui и короткая инструкция |

> [!NOTE]
> Шлюз OpenAI-совместимый. Claude Code ждёт Anthropic-совместимый адрес,
> поэтому ему нужен прокси вроде `claude-code-router`; `--setup` всё равно
> записывает значения в `~/.claude/settings.json`.

### Интерактивный режим

`rb-tui` без аргументов открывает главный экран: сверку каталога и конфига,
строку состояния (health, stable/unstable/dead, число проверок) и меню по группам:

- **Каталог** — добавить новые модели, убрать пропавшие, тест доступности, сводка в лог;
- **Метрики** — сводка с топом, аномалии, тренд и карточка модели;
- **Инструменты** — проверка конфига, diff, теги, фильтр, обновление, уведомления;
- **q** — выход.

Экран очищается и перерисовывается после каждого действия, результат ждёт Enter; `q` – выход, `Ctrl+C` и `EOF` завершают сессию.

## Команды

Полный список: `rb-tui --help`.

### Каталог и конфиг

| Команда | Что делает |
|---|---|
| `rb-tui --sync` | Сверить каталог, обновить конфиг и проверить порцию |
| `rb-tui --daemon --every 300` | Фоновый агент: сверять каталог и проверять одну модель каждые 5 минут |
| `rb-tui --schedule install` | Поставить агент в автозапуск (Windows: ключ `Run`, Linux: systemd user service, macOS: launchd) |
| `rb-tui --schedule status` | Проверить, стоит ли агент в автозапуске |
| `rb-tui --schedule remove` | Убрать агент из автозапуска |
| `rb-tui --report` | Отчёт о каталоге |
| `rb-tui --diff` | Diff конфига с последним бэкапом |
| `rb-tui --config-check` | Проверить JSONC, ключ, права, baseURL и каталог |
| `rb-tui --config <PATH>` | Указать конфиг вручную |
| `rb-tui --prune-backups [N]` | Удалить бэкапы старше N дней |

### Настройка и диагностика

| Команда | Что делает |
|---|---|
| `rb-tui --setup` | Ключ и конфиги агентов за один шаг (ключ спросит при необходимости) |
| `rb-tui --key <KEY>` | API-ключ для любой команды (перекрывает конфиг) |
| `rb-tui --agent <TARGET\|all>` | Ограничить `--setup` выбранными агентами (можно повторять) |
| `rb-tui --dry-run` | Показать план `--setup` без записи файлов |
| `rb-tui --doctor` | Проверить ключ, каталог и конфиги агентов |

### Источник каталога и другие агенты

| Команда | Что делает |
|---|---|
| `rb-tui --source auto\|api\|ide` | Источник каталога: `auto` (сначала кеш iishko-ide, потом API), `ide`, `api` (по умолчанию `auto`) |
| `rb-tui --ide-cache <PATH>` | `models-cache.json` от iishko-ide (или сохранённая выгрузка `GET /v1/models`) |
| `rb-tui --catalog-json [PATH]` | Каталог с метаданными в JSON (без пути - в stdout) |
| `rb-tui --list-agents` | Показать агентов и куда класть фрагмент |
| `rb-tui --export-agent <TARGET\|all>` | Фрагмент конфига для одного агента или для всех |
| `rb-tui --export-path <PATH>` | Куда писать фрагмент (без пути - в stdout; для `all` - каталог) |
| `rb-tui --export-model <MODEL>` | Основная модель фрагмента (по умолчанию первая в каталоге) |
| `rb-tui --api-key <KEY>` | Ключ в фрагменте (по умолчанию плейсхолдер `${REFORMBOSS_API_KEY}`) |

Куда класть фрагмент:

| Агент | Куда |
|---|---|
| `opencode` | Блок `providers.reformboss` в `opencode.json` / `opencode.jsonc` |
| `claude` | Блок `env` в `~/.claude/settings.json` |
| `codex` | `~/.codex/config.toml` |
| `continue` | Список `models` в `~/.continue/config.yaml` |
| `cline` / `roo` / `kilo` | Поля профиля «OpenAI Compatible» (настройки живут в хранилище VS Code, поэтому поля копируются) |
| `cursor` | Значения для Cursor → Settings → Models (файла конфига у Cursor нет) |
| `aider` | `.aider.conf.yml` |
| `openai` | Справочный JSON для любого другого OpenAI-совместимого агента |

### Проверки и метрики

| Команда | Что делает |
|---|---|
| `rb-tui --test` | Проверить порцию моделей |
| `rb-tui --probe-model <model>` | Проверить одну модель |
| `rb-tui --probe-budget N` | Размер порции за прогон (по умолчанию 50; `0` - без проб) |
| `rb-tui --probe-reset` | Снять паузу после срабатывания защиты |
| `rb-tui --daemon --every SEC` | Фоновый агент; одна проба за цикл (`--once` - один цикл) |
| `rb-tui --bench <model>` | Бенчмарк на 3 задачах |
| `rb-tui --compare <A> <B>` | A/B сравнение моделей |
| `rb-tui --speed <model>` | Замер tokens/s |

### Аналитика

| Команда | Что делает |
|---|---|
| `rb-tui --top [N]` | Топ моделей; `--sort ttft\|tps\|rate\|combined` |
| `rb-tui --stats` | Сводка: статусы и health score |
| `rb-tui --trend <model>` | Спарклайны TTFT/TTS/TPS |
| `rb-tui --history <model>` | ASCII-график TTFT |
| `rb-tui --info <model>` | Метрики, fingerprint, последняя ошибка |
| `rb-tui --anomalies` | Аномалии и смена fingerprint |
| `rb-tui --lifetime` | Когда появилась модель |
| `rb-tui --fuzzy <query>` | Найти и рекомендовать модель |
| `rb-tui --filter <tag>` | Фильтр по тегу |
| `rb-tui --tag <model> <tag>` | Поставить тег |
| `rb-tui --group-by-owner` | Группировка по `owned_by` |
| `rb-tui --prune-metrics [N]` | Удалить историю старше N дней |

### Дашборд и наблюдение

| Команда | Что делает |
|---|---|
| `rb-tui --serve` | Дашборд на `127.0.0.1:9090` |
| `rb-tui --serve-host <host>` | Другой адрес (не-loopback — без авторизации) |
| `rb-tui --watch` | Наблюдение каждые 5 минут |
| `rb-tui --watch-interval SEC` | Другой интервал |
| `rb-tui --watch-runs N` | Ограничить число циклов |

### Экспорт и уведомления

| Команда | Что делает |
|---|---|
| `rb-tui --json [path]` | Метрики в JSON |
| `rb-tui --export-html [path]` | HTML-отчёт |
| `rb-tui --export-csv [path]` | CSV |
| `rb-tui --webhook <URL>` | Сводка в Slack, Discord или generic |
| `rb-tui --test-notify` | Проверить desktop-уведомления |

### Обслуживание

| Команда | Что делает |
|---|---|
| `rb-tui --diag` | Диагностика для отчёта об ошибке |
| `rb-tui --debug-log [N]` | Показать папку отладки и последние N записей |
| `rb-tui --debug-clear` | Очистить журналы отладки |
| `rb-tui --report-bug [FILE]` | Открыть Issue с сохранённым отчётом |
| `rb-tui --update-check` | Проверить новую версию |
| `rb-tui --update` | Обновить бинарник |
| `rb-tui --uninstall` | Удалить кеш, ключ и бинарник |
| `rb-tui --version` | Версия |

### Фоновый агент и отладка

`--schedule install` ставит скрытый агент, который при входе запускает
`--daemon --every 300 --probe-budget 1`. Каждый цикл перечитывает каталог, правит
конфиг только при изменении набора моделей и проверяет одну самую давно проверенную
модель, так что за сутки обходится весь каталог.

Все неожиданные ошибки, неудачные пробы и циклы агента пишутся в папку отладки
(`%LOCALAPPDATA%\rb-tui\debug` на Windows, `~/.cache/...` на остальных) в формате
JSON Lines плюс отдельные файлы с полным traceback. Секреты вычищаются.

```bash
rb-tui --debug-log 80     # папка, размер, последние записи
rb-tui --debug-clear      # очистить журналы
```

Пока идёт отладка, лимиты намеренно мягкие: `REFORMBOSS_PROBE_BUDGET` (по умолчанию
50), `REFORMBOSS_PROBE_DELAY` (1 с), `REFORMBOSS_COOLDOWN` (15 мин) и
`REFORMBOSS_DAILY_BUDGET` (по умолчанию `0`, без лимита).

## Конфигурация

rb-tui ищет глобальный конфиг OpenCode так же, как сам OpenCode.

| ОС | Каталоги конфига | Кеш rb-tui |
|---|---|---|
| Linux | `$XDG_CONFIG_HOME/opencode`, `~/.config/opencode`, `/etc/opencode` | `~/.config/reformboss-tui` |
| macOS | `~/Library/Application Support/opencode`, `~/.config/opencode`, `/Library/Application Support/opencode` | `~/.config/reformboss-tui` |
| Windows | `%APPDATA%\opencode`, `~/.config/opencode`, `%ProgramData%\opencode` | `%LOCALAPPDATA%\rb-tui` |

В каталоге проверяются `opencode.jsonc` и `opencode.json` (`.jsonc` важнее).
Если `reformboss` есть только в другом файле из списка, выигрывает он.
Переопределение: `--config <файл>`, `RB_TUI_CONFIG` или `OPENCODE_CONFIG_DIR`.

### Каталог без API

iishko-ide хранит последний удачный каталог шлюза локально. rb-tui может читать
этот кеш вместо запроса `GET /v1/models`: просмотр и экспорт каталога не требуют
ни API-ключа, ни сети.

```bash
rb-tui --source ide --report
rb-tui --source ide --catalog-json catalog.json
```

| ОС | Кеш по умолчанию |
|---|---|
| Windows | `%USERPROFILE%\.iishko-ide\userdata\iishko\models-cache.json` |
| Linux / macOS | `~/.iishko-ide/userdata/iishko/models-cache.json` |

Базовый каталог - `$IISHKO_HOME`, если переменная задана. Для dev-сервера IDE
использует каталог `dev` вместо `userdata`; rb-tui берёт самый свежий из двух.
Файл можно указать явно: `--ide-cache <PATH>` или `RB_TUI_IDE_CACHE`.

В кеше только список моделей, и rb-tui читает его только на чтение.
Device-токены, `device.json` и `account.json` не открываются: учётные данные
не копируются и не извлекаются, ограничения шлюза остаются в силе. В отчёте
видны путь к кешу и его возраст; если список устарел, достаточно один раз
открыть iishko-ide. Если кеша нет, `--source auto` уходит в API при наличии
ключа, а `--source ide` печатает список проверенных путей.

### Экспорт каталога другим агентам

```bash
rb-tui --source ide --export-agent opencode
rb-tui --source ide --export-agent codex --export-model deepseek-v4.1-flash
rb-tui --source ide --export-agent all --export-path ./agent-configs
```

`--export-agent all --export-path <DIR>` пишет по файлу
`reformboss.<агент>.<расширение>` на каждого агента. Без `--export-path`
фрагмент уходит в stdout, чтобы его можно было сначала посмотреть. Чужие
конфиги rb-tui на месте не правит: у Cline/Roo/Kilo состояние в хранилище
VS Code, у Cursor файла конфига нет, а остальные конфиги лучше слить вручную.

Codex берёт ключ из `REFORMBOSS_API_KEY`; в остальных фрагментах остаётся
плейсхолдер `${REFORMBOSS_API_KEY}`, если не передан `--api-key`.
### Переменные окружения

| Переменная | Значение |
|---|---|
| `RB_TUI_CONFIG` | Путь к конфигу OpenCode |
| `RB_TUI_IDE_CACHE` | Путь к `models-cache.json` от iishko-ide или к сохранённой выгрузке каталога |
| `IISHKO_HOME` | Каталог данных iishko-ide (по умолчанию `~/.iishko-ide`) |
| `REFORMBOSS_API_KEY` | API-ключ, если конфиг использует `{env:REFORMBOSS_API_KEY}` или конфига нет |
| `REFORMBOSS_API_BASE_URL` | Переопределение базового URL API |
| `RB_TUI_REPO` | Репозиторий обновлений, по умолчанию `JeySerYT/rb-tui` |
| `RB_TUI_UPDATE_TTL` | Интервал проверки обновлений, секунды (`0` — каждый запуск) |
| `RB_TUI_NO_UPDATE_CHECK` | `1` — не проверять обновления |
| `RB_TUI_NO_CRASH_HOOK` | `1` — выключить перехват падений |
| `RB_TUI_NO_REPORT_PROMPT` | `1` — не спрашивать, только печатать ссылку |
| `REFORMBOSS_PROBE_BUDGET` | Моделей за прогон |
| `REFORMBOSS_PROBE_DELAY` | Пауза между запросами, секунды |
| `REFORMBOSS_DAILY_BUDGET` | Суточный лимит проб |
| `REFORMBOSS_COOLDOWN` | Пауза после срабатывания защиты, секунды |

### История метрик

- `metrics-history.jsonl` — полная история, одна JSON-запись на строку;
- `metrics-history.json` — последние 200 проб на модель для быстрых запросов;
- каталог кеша — в таблице выше.

## Дашборд

`rb-tui --serve` поднимает локальную панель. В ней поиск, фильтры по статусу,
провайдеру и тегу, сортировка, автообновление каждые 30 секунд и карточка
модели со спарклайнами и последними пробами. Экспорт: `/export.csv`,
`/export.json`. Эндпоинты: `/health`, `/api/view`, `/api/metrics`,
`/api/model/<id>`.

## Бережное тестирование

API ReformBoss считает массовый опрос подозрительным, поэтому rb-tui:

- проверяет только модели из живого каталога;
- берёт порцию 50 моделей (`--probe-budget`) по ротации;
- держит паузу 1 секунду + случайный разброс (`REFORMBOSS_PROBE_DELAY`);
- по умолчанию не ограничивает суточное число запросов, пока идёт отладка
  (`REFORMBOSS_DAILY_BUDGET`, `0` - без лимита);
- при первом детекте защиты останавливается и уходит в паузу на 15 минут
  (`REFORMBOSS_COOLDOWN`); уже собранные результаты сохраняются, непроверенные
  модели не помечаются dead;
- фоновый агент проверяет одну модель за цикл, поэтому интервал 5 минут - это
  всего 288 запросов в сутки.

## Отчёты об ошибках

Необработанная ошибка сохраняется в кеш (три последних отчёта), секреты
вычищаются, а в консоли предлагается открыть Issue:

```text
[Enter] открыть Issue на GitHub с заполненным отчётом
[v]     показать отчёт
[n]     выйти без отчёта
```

Форма Issue открывается в браузере с заполненными полями: токен в бинарник
не вшивается. `rb-tui --diag` печатает ту же диагностику без сети,
`rb-tui --report-bug` открывает Issue по последнему отчёту. В пайпах и CI
ничего не спрашивается.

## Обновление

```bash
rb-tui --update-check
rb-tui --update
```

Бинарник проверяет новую версию при каждом запуске (не чаще раза в час),
сверяет sha256 и атомарно заменяет себя. На Windows замена применяется после
выхода. Из исходников `--update` не работает – обновляйся через `pip`.

## Удаление

```powershell
rb-tui --uninstall              # спросит один раз перед удалением
rb-tui --uninstall --dry-run    # показать, что будет удалено
rb-tui --uninstall --yes        # без вопросов (установщики вызывают так)
irm https://raw.githubusercontent.com/JeySerYT/rb-tui/main/uninstall.ps1 | iex
```

```bash
rb-tui --uninstall --yes
curl -fsSL https://raw.githubusercontent.com/JeySerYT/rb-tui/main/uninstall.sh | sh
```

`--uninstall` удаляет только своё: кеш (метрики, сохранённый ключ, состояние
каталога, паузы проб, фрагменты агентов) и, если запущен бинарник, сам бинарник
вместе со строкой в PATH. Конфиги других агентов не трогаются. Два исключения:

| Флаг | Что делает |
|---|---|
| `--keep-cache` | Оставить метрики и сохранённый ключ |
| `--restore-config` | Вернуть конфиг OpenCode из самого свежего `.bak-*` перед `--setup` |

Бэкапы конфигов (`opencode.json.bak-*`) автоматически не удаляются. Если
бинарник не смог удалить себя (например, его переносили), скрипт печатает путь,
чтобы удалить вручную.

## Разработка

```bash
python3 -m unittest discover -s tests -v
```

Тесты не ходят в сеть: API, пробы и обновления подменяются моками.

У помощника для ширины ANSI и широких символов есть необязательная реализация
на Rust в `rust/rb_tui_rs` (PyO3). Без неё `rb_tui/textfit.py` делает то же
самое на Python, поэтому сборка остаётся необязательной:

```bash
pip install maturin
maturin develop --manifest-path rust/rb_tui_rs/Cargo.toml
```

В готовых бинарниках используется Python-реализация; Rust-модуль - ускоритель
для сборок из исходников.

```
rb_tui/
├── cli.py              # argparse и маршрутизация
├── commands.py         # общие сценарии: пробы, bench, watch
├── agent.py            # цикл фонового агента
├── interactive.py      # меню при запуске без аргументов
├── schedule.py         # автозапуск: Windows Run, systemd, launchd
├── paths.py            # конфиг и кеш по ОС
├── config.py           # чтение и правка JSONC
├── probe.py            # TTFT, TTS, TPS, bench, compare
├── guard.py            # бюджет, ротация, cooldown
├── metrics.py          # история, статусы, аномалии
├── render.py           # терминальные таблицы
├── textfit.py          # ширина с ANSI (необязательный Rust)
├── dashboard.py        # HTTP-сервер и HTML
├── dashboard_view.py   # view-model дашборда
├── alerts.py           # уведомления и вебхуки
├── export.py           # JSON, HTML, CSV
├── sync.py             # синхронизация и rollback
├── update.py           # самообновление
├── debug.py            # папка отладки, JSONL, traceback
├── crash.py            # отчёт о падении
├── console.py          # UTF-8, ANSI, пауза
└── utils.py            # цвета, JSONC, атомарная запись
```

Сборка бинарника: `scripts/build-binary.sh`. Релиз — тег `v*`; workflow собирает
пять платформ и публикует архивы с контрольными суммами. Беты (`*-beta.*`)
помечаются как pre-release. Установщики лежат по постоянным URL в корне
репозитория и не копируются в каждый релиз.

## Лицензия

MIT — см. [LICENSE](LICENSE).