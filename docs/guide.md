# Гид по rb-tui

Язык: **Русский** | [English](guide.en.md)

Разбор основных сценариев. Полный список команд – `rb-tui --help`, по любой
команде – `rb-tui <команда> --help`.

## Настройка

```bash
rb-tui setup         # ключ + конфиги OpenCode, Claude Code и других агентов
rb-tui doctor        # проверить всё разом: ключ, каталог, конфиги
```

## Каталог и конфиг

```bash
rb-tui                    # интерактивный режим: сверка, проверки, отладка
rb-tui sync               # сверить каталог, обновить конфиг, проверить модели
rb-tui sync --probe-budget 0   # только конфиг, пробы не тратить
rb-tui report             # отчёт: что в каталоге и что в конфиге
rb-tui config             # конфиг в порядке?
rb-tui config settings    # что настроено в rb-tui
```

### Спрятать слабые модели

Модели, которые стабильно не отвечают (`dead`) или отвечают через раз
(`unstable`), можно убрать из выбора OpenCode, не удаляя строки: rb-tui
комментирует их в jsonc и делает один бэкап на всю правку.

```bash
rb-tui config prune-unstable --dry-run   # список кандидатов, конфиг не тронут
rb-tui config prune-unstable             # спросит подтверждение
rb-tui config prune-unstable --dead-only # только dead, unstable оставить
rb-tui config prune-unstable -y          # без вопроса (для скриптов)
```

В интерактивном меню это кнопка `h`. Модели без замеров (`unknown`) и живые
(`stable`) не трогаются, как и модели чужих провайдеров. Рядом с моделью
остаётся комментарий `// спрятана по замерам с DATE`: чтобы вернуть модель,
раскомментируй строку или восстанови бэкап. Если правка сломала бы JSON, файл
не меняется. Без `--yes` в неинтерактивном режиме команда ничего не пишет и
завершается с кодом 1.

## Проверка моделей

```bash
rb-tui test                    # проверить порцию моделей (TTFT, TPS, health)
rb-tui test --model deepseek-v4   # только эта модель
rb-tui probe deepseek-v4       # проверить одну модель, с учётом cooldown
rb-tui bench deepseek-v4       # бенчмарк на типовых задачах
rb-tui bench a b               # сравнить две модели
rb-tui bench a --speed         # только tokens/s
```

## Метрики

```bash
rb-tui stats               # сводка по всем замерам
rb-tui stats top 10        # топ по TTFT; --sort tps | rate | combined
rb-tui stats history deepseek-v4   # таблица замеров модели
rb-tui stats trend deepseek-v4     # график задержек
rb-tui stats anomalies     # что деградировало
rb-tui stats owners        # сгруппировать по владельцу
rb-tui stats search быстро # нечёткий поиск по каталогу
rb-tui stats --json out.json     # выгрузка метрик (ещё --html, --csv)
```

## Фоновый агент

Раз в 5 минут сверяет каталог и проверяет одну модель – за сутки обходится весь
список:

```bash
rb-tui agent install            # поставить в автозапуск
rb-tui agent install --every 600 --probe-budget 2
rb-tui agent                  # стоит ли он в автозапуске
rb-tui agent cycle            # один цикл прямо сейчас
rb-tui agent run              # цикл в этом терминале, без автозапуска
rb-tui agent watch --runs 3   # смотреть каталог N раз с интервалом
rb-tui agent log --lines 30   # последние строки agent.log
rb-tui agent remove           # убрать из автозапуска
```

## Настройки и чистка

```bash
rb-tui config settings backups_enabled=off  # не плодить бэкапы конфига
rb-tui config settings backups_keep=10      # держать не больше N копий
rb-tui config settings                      # текущие настройки и путь к файлу
rb-tui config prune                         # бэкапы старше 30 и метрики старше 90 дней
rb-tui config prune --backups 7             # только бэкапы
rb-tui config tag deepseek-v4 work          # тег модели для фильтра
rb-tui config agents                        # куда умеем писать конфиги
```

## Телеметрия

По умолчанию наружу не уходит ничего: адрес приёмника пуст. Локально копится
очередь в `CACHE/telemetry.jsonl` – версия, ОС, Python, имя команды или модели
и числа замеров (TTFT, TPS, время, токены). Ключей, адресов шлюза, путей к
файлам и текстов запросов в ней нет.

```bash
rb-tui config telemetry-dump                     # что в очереди и куда уйдёт
rb-tui config settings telemetry_enabled=false   # выключить совсем
rb-tui --no-telemetry stats top 5                # выключить на один запуск
RB_TUI_TELEMETRY=0 rb-tui sync                   # то же через окружение (CI)
rb-tui config settings telemetry_endpoint=https://ваш-приёмник/v1
rb-tui config telemetry-send                     # отправить очередь вручную
```

Отправка фоновая и по желанию: заданный `telemetry_endpoint` принимает POST
`{"install": "<хеш установки>", "events": [...]}`. Приёмник для своего GitHub
репозитория лежит в `.github/workflows/telemetry.yml` и
`tools/telemetry_receiver.py` – он пишет события в Gist. Событие можно
посмотреть до отправки: `rb-tui config telemetry-dump`.

## Уведомления

```bash
rb-tui debug --notify                # проверить desktop-уведомления
rb-tui stats --webhook https://...   # сводка в Slack, Discord или generic
Все события одного цикла (`sync` или агента) сворачиваются в один тост: новые
модели, мёртвые модели и аномалии идут одним списком, чтобы Windows не играл
звук несколько раз подряд. Звук по умолчанию выключен, вернуть его можно
`RB_TUI_NOTIFY_SOUND=1`. Тело обрезается до 8 строк, о новых моделях не
напоминаем повторно 7 суток.
```

## Каталог без API

iishko-ide хранит копию каталога локально – rb-tui читает её без запросов к
шлюзу:

```bash
rb-tui --source ide report
rb-tui --source ide config export --path ./configs
```

## Экспорт другим агентам

```bash
rb-tui config export opencode
rb-tui config export codex --model deepseek-v4.1-flash
rb-tui --source ide config export all --path ./configs
```

## Дашборд

```bash
rb-tui serve                 # http://127.0.0.1:9090 – поиск, фильтры, карточки
rb-tui serve --port 9091     # другой порт
rb-tui serve status          # работает ли и где
rb-tui serve stop            # остановить, не ища окно с Ctrl+C
```

## Отладка и обновление

```bash
rb-tui diag                 # диагностика для отчёта об ошибке
rb-tui debug                # последние 40 записей из папки отладки
rb-tui debug 50             # последние 50
rb-tui debug --clear        # очистить журналы
rb-tui debug --report       # открыть Issue с приложенной диагностикой
rb-tui update --check       # проверить новую версию
rb-tui update               # обновить бинарник
rb-tui uninstall --dry-run  # показать, что будет удалено
```

## Старые плоские флаги

`--sync`, `--serve-port`, `--top 5`, `--probe-model` и остальные 60 флагов
по-прежнему работают: скрипты и прошлые команды из README переписывать не
нужно. В `--help` они спрятаны, чтобы справка осталась на один экран. Из
главных глаголов добавилось только то, чего не хватало: `rb-tui version` и
`rb-tui serve stop`.
