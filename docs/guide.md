# Гид по rb-tui

Язык: **Русский** | [English](guide.en.md)

Разбор основных сценариев. Полный список флагов – `rb-tui --help`.

## Настройка

```bash
rb-tui --setup         # ключ + конфиги OpenCode, Claude Code и других агентов
rb-tui --doctor        # проверить всё разом: ключ, каталог, конфиги
```

## Каталог и конфиг

```bash
rb-tui                # интерактивный режим: сверка, проверки, отладка
rb-tui --sync          # сверить каталог, обновить конфиг, проверить модели
rb-tui --report        # отчёт: что в каталоге и что в конфиге
```

## Проверка моделей

```bash
rb-tui --test          # проверить порцию моделей (TTFT, TPS, health)
rb-tui --probe-model deepseek-v4   # проверить одну модель
rb-tui --top 10        # топ по TTFT; --sort tps | rate | combined
rb-tui --trend deepseek-v4  # график задержек
```

## Фоновый агент

Раз в 5 минут сверяет каталог и проверяет одну модель – за сутки обходится весь список:

```bash
rb-tui --schedule install    # поставить в автозапуск
rb-tui --schedule status     # проверить, работает ли
rb-tui --schedule remove     # убрать из автозапуска
```

## Уведомления

```bash
rb-tui --test-notify               # проверить desktop-уведомления
rb-tui --webhook https://...       # сводка в Slack, Discord или generic
```

## Каталог без API

iishko-ide хранит копию каталога локально – rb-tui читает её без запросов к шлюзу:

```bash
rb-tui --source ide --report
rb-tui --source ide --catalog-json catalog.json
```

## Экспорт другим агентам

```bash
rb-tui --source ide --export-agent opencode
rb-tui --source ide --export-agent codex --export-model deepseek-v4.1-flash
rb-tui --source ide --export-agent all --export-path ./configs
```

## Дашборд

```bash
rb-tui --serve         # http://127.0.0.1:9090 – поиск, фильтры, карточки моделей
```

## Отладка и обновление

```bash
rb-tui --diag               # диагностика для отчёта об ошибке
rb-tui --debug-log 50       # последние записи из папки отладки
rb-tui --update-check       # проверить новую версию
rb-tui --update             # обновить бинарник
```